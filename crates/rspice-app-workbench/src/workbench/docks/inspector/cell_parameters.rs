//! The Parameters section of a cell drawn as a schematic, shown where its
//! sheet and where its symbol is inspected with nothing selected.
//!
//! It lists what each placed copy can set, with the default a copy that sets
//! nothing runs with, and opens Cell parameters to change the list.

use egui::Ui;
use rspice_ui_kit::panels::inspector::muted_inspector_copy;
use rspice_ui_kit::panels::{property_row, section_header_action};
use rspice_ui_kit::widgets::{Problem, problem_line};

use crate::workbench::app_state::Model;
use crate::workbench::framework::requests::EditCellParameters;
use crate::workbench::state::WorkbenchSession;

/// Draw the section, where the cell in front declares its own parameters.
pub fn cell_parameters_section(ui: &mut Ui, model: &Model, workbench: &mut WorkbenchSession) {
    let Some(drawing) = model.parameter_drawing() else {
        return;
    };
    let editable = !model.schematic_edit_read_only();
    if section_header_action(ui, "Parameters", "Edit\u{2026}", editable).clicked() {
        workbench.outbox.push(EditCellParameters);
    }
    match model.declared_cell_parameters(&drawing) {
        Err(refusal) => {
            problem_line(ui, Problem::Failure, &refusal);
        }
        Ok(parameters) if parameters.is_empty() => {
            muted_inspector_copy(
                ui,
                "This cell declares no parameters, so every placed copy is the same.",
            );
        }
        Ok(parameters) => {
            for parameter in &parameters {
                let default = parameter.default_display().unwrap_or_default();
                let value = match parameter.units.as_deref() {
                    Some(unit) => format!("{default} {unit}"),
                    None => default,
                };
                let row = property_row(ui, &parameter.name, &value);
                if let Some(description) = parameter.description.as_deref() {
                    row.on_hover_text(description);
                }
            }
        }
    }
}
