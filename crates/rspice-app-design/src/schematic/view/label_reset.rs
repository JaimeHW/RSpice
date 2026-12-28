//! Reset selected component fields and local net names in one undo step.
use super::{Model, WorkbenchSession, sheet_visibility::off_active_sheet, sync_active_schematic};
use rspice_design::schematic::{label_position::LabelPosition, net_label::NetLabelKind};

pub(crate) fn selection_holds_placed_text(model: &Model) -> bool {
    let selection = &model.schematic.session.editor.selection;
    let doc = model.schematic.document();
    (!selection.components.is_empty()
        && doc.components.iter().any(|part| {
            selection.components.contains(&part.id)
                && (part.name_label_pos != LabelPosition::Auto
                    || part.value_label_pos != LabelPosition::Auto
                    || !part.value_pieces.is_empty())
        }))
        || (!selection.net_labels.is_empty()
            && doc.net_labels.iter().any(|label| {
                label.text_offset.is_some()
                    && label.kind == NetLabelKind::Local
                    && label.drawing.is_native()
                    && selection.net_labels.contains(&label.id)
            }))
}

/// Why Reset label position cannot run now, or `None` when it can.
pub(crate) fn reset_block_reason(model: &Model) -> Option<&'static str> {
    if model.schematic_edit_read_only() {
        Some("the active schematic is read-only")
    } else if !selection_holds_placed_text(model) {
        Some("select a moved part label or a locked net name")
    } else {
        None
    }
}

/// Reset label position as a command runs it, and say what it did.
pub(crate) fn run_reset_label_position(model: &mut Model, wb: &mut WorkbenchSession) {
    if model.schematic_edit_read_only() {
        wb.prompt_warning("The active schematic is read-only.");
        return;
    }
    model.retain_selection_on_active_sheet();
    let symbols = model.schematic_symbol_context();
    if model
        .schematic
        .reset_label_positions(off_active_sheet(&model.workspace), |part| {
            symbols.resolved_symbol(part)
        })
    {
        sync_active_schematic(model, wb);
        wb.prompt("Selected labels returned to automatic placement.");
    } else {
        wb.prompt("Selected labels already use automatic placement.");
    }
}
