//! Preview the active sheet's safe lettering repairs. Keep geometry work
//! out of the modal paint loop and revalidate the sheet before committing.
use crate::schematic::view::sheet_visibility::off_active_sheet;
use crate::ui::widgets::{Dialog, DialogChoice, DialogSize};
use crate::workbench::app::{
    actions::workspace::design_checks::layout_findings, schematic_editor_request_source,
};
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;
use rspice_design::schematic::{
    label_side::{LabelGround, arranged_label_sides},
    net_label::{NetLabel, NetLabelSide},
};
use rspice_schematic_editor::requests::EditorRequestSource;
use rspice_ui_kit::widgets::table::{Cell, Column, DataTable, Group, TableState};

#[derive(Debug, Clone)]
struct Row {
    object: String,
    location: String,
    change: String,
}

#[derive(Debug, Clone, Default)]
pub struct CleanupDialogState {
    pub open: bool,
    source: Option<EditorRequestSource>,
    rows: Vec<Row>,
    changes: usize,
    table: TableState,
}

/// Where `label`'s name stands on `side`, or which way its flag runs there.
fn side(label: &NetLabel, side: NetLabelSide) -> &'static str {
    if label.kind.is_off_sheet() {
        return match side.along_wire() {
            NetLabelSide::Left => "Left",
            NetLabelSide::Above => "Up",
            NetLabelSide::Below => "Down",
            _ => "Right",
        };
    }
    match side {
        NetLabelSide::Right => "Upper right",
        NetLabelSide::Left => "Upper left",
        NetLabelSide::Above => "Above",
        NetLabelSide::Below => "Below",
        NetLabelSide::BelowRight => "Lower right",
        NetLabelSide::BelowLeft => "Lower left",
        NetLabelSide::RisingAbove => "Upward above",
        NetLabelSide::RisingBelow => "Upward below",
        NetLabelSide::RisingBeside => "Upward beside",
    }
}

impl CleanupDialogState {
    pub(crate) fn preview(&mut self, model: &mut Model) {
        let symbols = model.frame_symbol_context();
        let doc = model.schematic.document();
        let hidden = off_active_sheet(&model.workspace);
        let turns = arranged_label_sides(LabelGround::of(doc, &hidden), |part| {
            symbols.resolved_symbol(part)
        });
        let mut rows = Vec::with_capacity(turns.len());
        // The planner walks labels in document order. Preview only their
        // visible copies, leaving all other sheet objects borrowed.
        let mut labels = doc
            .net_labels
            .iter()
            .filter(|label| !hidden(label.id))
            .cloned()
            .collect::<Vec<_>>();
        let mut turns = turns.into_iter().peekable();
        for label in &mut labels {
            if let Some((_, to)) = turns.next_if(|&(id, _)| id == label.id) {
                rows.push(Row {
                    object: label.name.clone(),
                    location: format!("{}, {}", label.pos.x, label.pos.y),
                    change: format!("{} → {}", side(label, label.side), side(label, to)),
                });
                label.side = to;
            }
        }
        let changes = rows.len();
        rows.extend(
            layout_findings(model, &symbols, &labels)
                .into_iter()
                .map(|issue| Row {
                    object: issue.name,
                    location: format!("{}, {}", issue.at.x, issue.at.y),
                    change: issue.message.to_owned(),
                }),
        );
        *self = Self {
            open: true,
            source: Some(schematic_editor_request_source(model)),
            rows,
            changes,
            table: TableState::default(),
        };
    }

    pub fn change_count(&self) -> usize {
        self.changes
    }

    pub fn apply(&mut self, model: &mut Model, wb: &mut WorkbenchSession) {
        let preview = std::mem::take(self);
        if !preview.open || preview.changes == 0 {
            return;
        }
        if model.schematic_edit_read_only()
            || preview.source != Some(schematic_editor_request_source(model))
        {
            wb.prompt_warning("The sheet changed or is read-only. Reopen Clean up schematic.");
            return;
        }
        super::selection::commands::arrange_net_labels(model, wb);
    }

    pub(crate) fn render(
        &mut self,
        model: &mut Model,
        wb: &mut WorkbenchSession,
        ctx: &egui::Context,
    ) {
        if !self.open {
            return;
        }
        let review = self.rows.len() - self.changes;
        let mut groups = Vec::new();
        if self.changes != 0 {
            groups.push(Group::new("Move net labels", 0));
        }
        if review != 0 {
            groups.push(Group::new("Needs manual review", self.changes));
        }
        let hint = match self.changes {
            0 if review == 0 => "No layout conflicts found on this sheet.".to_owned(),
            0 => "Run Check cellview to locate these warnings in Problems.".to_owned(),
            1 => "Move 1 label in one undo step.".to_owned(),
            n => format!("Move {n} labels in one undo step."),
        };
        let dialog = Dialog::new("Clean up schematic", "Apply")
            .description(
                "Move crowded labels on this sheet. Pins, wires and anchors stay in place.",
            )
            .size(DialogSize::Transaction)
            .flush_body()
            .overlay_scrollbar()
            .ghost(if self.changes == 0 { "Close" } else { "Cancel" })
            .primary_enabled(self.changes > 0 && !model.schematic_edit_read_only())
            .hint(hint);
        let choice = dialog.show(ctx, |ui| {
            if self.rows.is_empty() {
                return;
            }
            let columns = [
                Column::name("Object", 95.0).unsortable(),
                Column::words("Position", 104.0).unsortable(),
                Column::name("Change or warning", 240.0).unsortable(),
            ];
            let _ = DataTable::new("design.cleanup", &columns, self.rows.len())
                .state(&mut self.table)
                .groups(&groups)
                .max_height(ui.available_height().min(320.0))
                .show(ui, |i| {
                    let row = &self.rows[i];
                    vec![
                        Cell::text(&row.object),
                        Cell::faint(&row.location),
                        Cell::text(&row.change),
                    ]
                });
        });
        match choice {
            DialogChoice::Primary => self.apply(model, wb),
            DialogChoice::Ghost | DialogChoice::Cancelled => *self = Self::default(),
            _ => {}
        }
    }
}
