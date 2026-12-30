//! Moving the design canvas to another cell view or occurrence: opening a
//! view, descending into an instance, focusing a breadcrumb or ascending,
//! and opening what the selected instance is an instance of.
//!
//! Each move commits the inspector's pending edit, lets go of a canvas drag,
//! files the schematic on screen back into the workspace, and carries the
//! net highlight across the step where the policy says so. It reads and
//! writes the parts of the design slot that hold those, the model, the
//! session, and the runs whose facts the check projection is stated under.

use std::collections::BTreeMap;

use crate::diagnostics::LogAnchor;
use crate::schematic::view::violations::location_anchor;
use crate::state::part_placement::PartPlacement;
use crate::state::{CellViewRef, LibraryCellInstance, Point, RetainedSimulationState, SheetId};
use crate::workbench::app::actions::hierarchy_net_highlight::NetCarry;
use crate::workbench::app::dialogs::hierarchy::subcircuit_source::{
    self, SubcircuitSourceDialogState,
};
use crate::workbench::app_state::Model;
use crate::workbench::state::{WorkbenchSession, Workspace, WorkspaceDocumentId};
use rspice_app_runs::workbench::slots::runs::RunsState;
use rspice_app_workbench::workbench::chrome::document_bar::record_active_document;
use rspice_app_workbench::workbench::framework::requests::ShowOnSchematic;
use rspice_design::drc::DrcSeverity;
use rspice_design::schematic::selection::Selection;
use rspice_schematic_editor::symbol_editor::session::SymbolSelection;

use super::symbol_document::cycle_active_symbol_pin_finding;
use super::{
    SchematicRestoreParts, bump_active_schematic_epoch, commit_pending_inspector_edit,
    hierarchical_edit_in_place_enabled, highlight_failed_run_sites, schematic_for_workspace,
    selected_hierarchy_master, sync_active_schematic, veriloga_source_for_component,
};

/// What moving the canvas to another cell view or occurrence reads and
/// writes: the design slot's restore parts, its canvas hover and view
/// centre, and the highlight each occurrence held when it was left; the
/// model; the session; and the runs.
pub struct NavigationParts<'a> {
    pub(crate) restore: SchematicRestoreParts<'a>,
    pub(crate) canvas_hover: &'a mut Option<(f64, f64)>,
    pub(crate) canvas_view_center: &'a mut Option<(f64, f64)>,
    pub(crate) occurrence_net_highlights: &'a mut BTreeMap<String, String>,
    pub(crate) model: &'a mut Model,
    pub(crate) wb: &'a mut WorkbenchSession,
    pub(crate) runs: &'a RunsState,
    /// The subcircuit text open for reading, what a subcircuit instance is
    /// an instance of.
    pub(crate) subcircuit_source: &'a mut SubcircuitSourceDialogState,
}

impl NavigationParts<'_> {
    /// Open `reference` in front. A view the library does not hold is
    /// refused in a notice: no document is made up for a view that is
    /// gone.
    pub fn open_workspace_view(&mut self, reference: CellViewRef) {
        if self.model.workspace.content.active_view != reference {
            if !commit_pending_inspector_edit(self.model, self.wb) {
                return;
            }
            self.restore.drag.cancel_schematic_drag(self.model);
        }
        sync_active_schematic(self.model, self.wb);
        if self.model.workspace.content.active_view == reference {
            record_active_document(self.wb, &WorkspaceDocumentId::CellView(reference));
            return;
        }
        // A reference to a view since removed is found only on the press.
        let Some(view_type) = self.model.cell_view_type(&reference) else {
            self.model
                .report_failure("View not opened", view_not_in_library(&reference));
            return;
        };
        *self.canvas_hover = None;
        *self.canvas_view_center = None;
        self.model
            .workspace
            .activate_view(reference.clone(), view_type);
        // The tab strip shows the view in front as the window's active
        // document, whichever way it was opened, so its tab is the one
        // marked and every other tab still opens its own view.
        record_active_document(self.wb, &WorkspaceDocumentId::CellView(reference.clone()));
        self.model.library_manager.select_view(
            &reference.library,
            &reference.cell,
            &reference.view,
        );
        let schematic_reference = self.model.workspace.content.active_schematic_reference();
        self.model.schematic =
            schematic_for_workspace(&mut self.restore, self.model, &schematic_reference);
        self.bump_active_schematic_epoch();
        self.refresh_active_design_check_projection();
        self.wb
            .prompt(format!("Opened {}.", reference.display_path()));
    }

    /// Switch to the schematic `target` and arm `binding` there, as the
    /// shelf arms a cell.
    pub(crate) fn arm_cell_in_schematic(
        &mut self,
        target: CellViewRef,
        binding: LibraryCellInstance,
    ) {
        self.arm_part_in_schematic(target, PartPlacement::CellInstance(Box::new(binding)));
    }

    /// Switch to the schematic `target` and arm `placement` there, as the
    /// shelf arms a part. Nothing is armed where the schematic cannot come
    /// forward or takes no edits; a notice says why.
    pub(crate) fn arm_part_in_schematic(&mut self, target: CellViewRef, placement: PartPlacement) {
        self.open_workspace_view(target.clone());
        if self.model.workspace.content.active_view != target {
            return;
        }
        self.wb.activate(Workspace::Design);
        if self.model.drawing_in_front_read_only() {
            self.wb.prompt_warning(format!(
                "{} is read-only, so nothing can be placed on it.",
                target.display_path()
            ));
            return;
        }
        rspice_app_state::workbench::app::schematic::placement::arm_part_placement(
            self.model, placement,
        );
    }

    /// Open `symbol` in the symbol editor, where it is finished by hand,
    /// with `pins` selected, ready to be placed.
    pub(crate) fn open_symbol_with_pins_selected(
        &mut self,
        symbol: Option<CellViewRef>,
        pins: Vec<String>,
    ) {
        if let Some(symbol) = symbol {
            self.open_workspace_view(symbol);
        }
        self.restore.symbol.editor.set_selection(SymbolSelection {
            pins: pins.into_iter().collect(),
            ..SymbolSelection::default()
        });
    }

    /// Descend into a hierarchical instance: open its master and record the
    /// instance name on the active document's occurrence. Without an instance
    /// there is no occurrence step to record, so the master opens as its own
    /// design root rather than inheriting a name it was not reached by.
    pub fn descend_into_instance(&mut self, instance: Option<String>, reference: CellViewRef) {
        if !commit_pending_inspector_edit(self.model, self.wb) {
            return;
        }
        self.restore.drag.cancel_schematic_drag(self.model);
        sync_active_schematic(self.model, self.wb);
        let Some(view_type) = self.model.cell_view_type(&reference) else {
            self.model
                .report_failure("View not opened", view_not_in_library(&reference));
            return;
        };
        let carried = self.leave_occurrence_net_highlight(match &instance {
            Some(name) => NetCarry::Descend(name.clone()),
            None => NetCarry::Nothing,
        });
        match instance {
            Some(name) => self
                .model
                .workspace
                .descend_into(name, reference.clone(), view_type),
            None => self
                .model
                .workspace
                .open_as_root(reference.clone(), view_type),
        }
        record_active_document(self.wb, &WorkspaceDocumentId::CellView(reference.clone()));
        self.model
            .workspace
            .content
            .set_active_read_only_reference(false);
        self.model.library_manager.select_view(
            &reference.library,
            &reference.cell,
            &reference.view,
        );
        let schematic_reference = self.model.workspace.content.active_schematic_reference();
        self.model.schematic =
            schematic_for_workspace(&mut self.restore, self.model, &schematic_reference);
        self.bump_active_schematic_epoch();
        self.refresh_active_design_check_projection();
        self.enter_occurrence_net_highlight(carried);
        self.wb
            .prompt(format!("Entered {}.", reference.display_path()));
    }

    /// Descend into `instance` to look at it without editing: the occurrence
    /// step is recorded as Edit in place records it, so Return goes back up,
    /// and the master's document refuses edits. A master already open and
    /// editable keeps its marking, as an open document keeps the one it was
    /// opened with: the descent shows that tab at this occurrence and never
    /// turns the reader's own editing tab read-only.
    pub fn descend_read_only(&mut self, instance: String, reference: CellViewRef) {
        let open_for_editing = self
            .model
            .workspace
            .content
            .open_views
            .iter()
            .any(|open| open.reference == reference && !open.read_only_reference);
        self.descend_into_instance(Some(instance), reference.clone());
        if self.model.workspace.content.active_view != reference {
            // Refused, and the refusal is in a notice.
            return;
        }
        let path = reference.display_path();
        if open_for_editing {
            self.wb.prompt(format!(
                "Entered {path}. It is already open for editing, so it stays editable."
            ));
            return;
        }
        self.model
            .workspace
            .content
            .set_active_read_only_reference(true);
        self.wb.prompt(format!("Entered {path} read-only."));
    }

    /// Open `reference` on its own, editable: a design root reached through
    /// nothing, whatever occurrence or read-only marking its document carried
    /// when it was opened before. This is the isolated way into a block.
    pub fn open_isolated(&mut self, reference: CellViewRef) {
        self.descend_into_instance(None, reference.clone());
        if self.model.workspace.content.active_view == reference {
            self.wb.prompt(format!(
                "Opened {} as its own root.",
                reference.display_path()
            ));
        }
    }

    /// Ascend one hierarchy level (the U gesture / pathbar action).
    pub fn ascend_workspace_level(&mut self) {
        let depth = self.model.workspace.content.occurrence_depth();
        if depth >= 2 {
            self.focus_workspace_breadcrumb(depth - 2);
        }
    }

    pub fn focus_workspace_breadcrumb(&mut self, index: usize) {
        if !commit_pending_inspector_edit(self.model, self.wb) {
            return;
        }
        self.restore.drag.cancel_schematic_drag(self.model);
        sync_active_schematic(self.model, self.wb);
        // One level up carries the highlight out through the port; a longer
        // jump restores what the level held.
        let carried = self.leave_occurrence_net_highlight(
            if index + 2 == self.model.workspace.content.occurrence_depth() {
                NetCarry::Ascend
            } else {
                NetCarry::Nothing
            },
        );
        if let Some(reference) = self.model.workspace.focus_breadcrumb(index) {
            record_active_document(self.wb, &WorkspaceDocumentId::CellView(reference.clone()));
            self.model.library_manager.select_view(
                &reference.library,
                &reference.cell,
                &reference.view,
            );
            self.model.schematic =
                schematic_for_workspace(&mut self.restore, self.model, &reference);
            self.bump_active_schematic_epoch();
            self.refresh_active_design_check_projection();
            self.enter_occurrence_net_highlight(carried);
            self.announce_stale_instances();
        }
    }

    /// A block whose ports changed below leaves its instances up here
    /// behind; the level the author arrives at says which, and names the
    /// step that brings them all up to date.
    fn announce_stale_instances(&mut self) {
        let stale = self.model.schematic.stale_instance_interfaces(
            &self.model.library_manager,
            &self.model.workspace.content.schematic_buffers,
        );
        let notice = match stale.as_slice() {
            [] => return,
            [one] => format!(
                "{one} no longer presents its master's interface; \
                 Update all instances brings it up to date."
            ),
            many => format!(
                "{} no longer present their masters' interfaces; \
                 Update all instances brings them up to date.",
                many.join(", ")
            ),
        };
        self.wb.prompt_warning(notice);
    }

    /// Open the exact Verilog-A source owned by a bound schematic instance.
    /// Resolution happens before any workspace mutation, so stale or partial
    /// bindings fail closed and leave the active document untouched.
    pub(crate) fn open_veriloga_source_for_component(&mut self, component_id: u64) -> bool {
        let Some(reference) = veriloga_source_for_component(self.model, component_id) else {
            return false;
        };
        // The module is a view of the cell, so it opens as a Design document
        // beside the schematic it was reached from.
        self.open_workspace_view(reference);
        self.wb.activate(crate::workbench::state::Workspace::Design);
        true
    }

    /// Open what the one selected instance is an instance of: descend into
    /// its schematic master, or, for a Verilog-A instance, open its module's
    /// cell view. A module has no occurrences below it, so that is not a
    /// descent and records no occurrence step.
    pub(crate) fn open_selected_instance_master(&mut self) {
        if let Some(component_id) = self
            .model
            .schematic
            .session
            .editor
            .selection
            .single_component()
            && self.open_veriloga_source_for_component(component_id)
        {
            return;
        }
        let Some((instance_name, reference)) = selected_hierarchy_master(self.model) else {
            self.wb
                .prompt_warning("Select one instance with a resolved schematic master first.");
            return;
        };
        if hierarchical_edit_in_place_enabled(self.model) {
            self.descend_into_instance(Some(instance_name), reference);
        } else {
            self.open_isolated(reference);
        }
    }

    /// Open the text of the `.subckt` instance `instance` stands on, to read:
    /// a subcircuit has no drawing to descend into. Why there is no text to
    /// show goes to the status bar.
    pub(crate) fn open_subcircuit_text(&mut self, instance: u64) {
        // The instance's own refusals grey the command; what is left is a
        // file that is not there or cannot be read.
        if let Err(refusal) =
            subcircuit_source::open_subcircuit_source(self.subcircuit_source, self.model, instance)
        {
            self.model
                .report_failure("Subcircuit text not opened", refusal);
        }
    }

    /// Show `place`: open its drawing, bring the sheet that draws it
    /// forward, select what it names and centre the canvas on it. Every
    /// route that shows the reader an object (a finding, a Find hit, a
    /// Navigator row, a result row) takes this one, so an
    /// object on another sheet or in another cell view is never selected
    /// where nobody can see it. Returns whether the canvas arrived: a drawing
    /// or a sheet that will not come forward has said why, and the reader
    /// stays where they were.
    pub fn show_on_schematic(&mut self, place: ShowOnSchematic) -> bool {
        let ShowOnSchematic {
            cell_view,
            sheet,
            point,
            selection,
        } = place;
        if !self.show_sheet(&cell_view, sheet) {
            return false;
        }
        let editor = &mut self.model.schematic.session.editor;
        editor.center_request = Some(point);
        editor.net_highlight.clear();
        editor.selection = selection;
        true
    }

    /// Bring `sheet` of `cell_view` forward in the Design workspace, opening
    /// the drawing first where another is open. Returns whether it came: a
    /// drawing or a sheet that will not come forward has said why, and the
    /// reader stays where they were.
    pub fn show_sheet(&mut self, cell_view: &CellViewRef, sheet: Option<SheetId>) -> bool {
        // The point and the object are the drawing's own, so the drawing
        // opens first. A view that will not open (an edit in the inspector
        // that cannot commit) leaves the reader where they were rather than
        // selecting in the wrong view.
        let active = |model: &Model| {
            cell_view
                .key()
                .eq_ignore_ascii_case(&model.workspace.content.active_schematic_reference().key())
        };
        if !active(self.model) {
            self.open_workspace_view(cell_view.clone());
            if !active(self.model) {
                self.wb.prompt_warning(format!(
                    "{} could not be opened, so it cannot be shown.",
                    cell_view.display_path()
                ));
                return false;
            }
        }
        // An object on another sheet is drawn nowhere until its sheet is in
        // view, and the canvas keeps no selection off the sheet in view.
        if let Some(sheet) = sheet
            && self.model.active_sheet_id() != Some(sheet)
        {
            let outcome = self.model.activate_sheet(sheet, self.restore.drag.let_go());
            if self.wb.report(outcome).is_err() {
                return false;
            }
        }
        self.wb.activate(Workspace::Design);
        true
    }

    /// Follow `anchor` to what it points at: the object or pin in its
    /// drawing, the objects a failed run named, or the run a row names.
    pub fn navigate_to_log_anchor(&mut self, anchor: LogAnchor) {
        match anchor {
            LogAnchor::Schematic {
                cell_view,
                x,
                y,
                component,
                wire,
                sheet,
            } => {
                let mut selection = Selection::default();
                if let Some(id) = component {
                    selection.select_component(id);
                }
                if let Some(id) = wire {
                    selection.select_wire(id);
                }
                self.show_on_schematic(ShowOnSchematic {
                    cell_view,
                    sheet,
                    point: Point::new(x, y),
                    selection,
                });
            }
            LogAnchor::Symbol {
                reference,
                pin_name,
                point,
            } => {
                self.open_workspace_view(reference);
                self.wb.activate(Workspace::Design);
                self.restore.symbol.editor.select_pin(pin_name);
                // Edited in place, the canvas looks at the parent sheet
                // through the session's own camera, which brings the whole
                // instance, every pin of it, into view when it leaves any
                // of it out.
                if let Some(session) = super::symbol_in_place::in_place_session_mut(
                    &mut self.restore.symbol.in_place,
                    self.model,
                ) {
                    session.entering = true;
                    return;
                }
                if let Some(point) = point {
                    let zoom = self.restore.symbol.editor.zoom.max(1.0);
                    self.restore.symbol.editor.pan =
                        (-(point.x as f32) * zoom, -(point.y as f32) * zoom);
                }
                self.restore.symbol.editor.needs_fit = false;
            }
            LogAnchor::Simulation { nets, devices } => {
                highlight_failed_run_sites(self.model, self.wb, &nets, &devices);
            }
            LogAnchor::ResultRun { run_sequence } => {
                // Select first, activate second: landing in Results on
                // whichever run happened to be selected would be a different
                // dataset than the row named.
                if self.model.simulation.select_run_by_sequence(run_sequence) {
                    self.wb.activate(Workspace::Results);
                } else {
                    self.wb
                        .prompt_warning(RetainedSimulationState::retired_run_message(run_sequence));
                }
            }
        }
    }

    /// Jump the view to the next (`step` = 1) or previous (−1) finding,
    /// ordered worst severity first. Selects the offending object where one
    /// exists and centers the canvas on the anchor; node/global findings have
    /// no spot and stay in the console and pill.
    ///
    /// The finding it lands on becomes *the* current finding — the same selection
    /// the Problems grid draws its current row from, held by canonical identity in
    /// the diagnostic store. It used to be an index into the list this function
    /// sorts for itself, which no other surface could read and which a
    /// republished batch silently repointed.
    pub fn cycle_violation(&mut self, step: isize) {
        // A symbol view's findings are the pin checks', which address a pin on a
        // symbol rather than a spot in a drawing — and they are published as
        // records, so the tour reads them from the store and names each one by
        // the identity the grid names it by.
        //
        // With no findings, or none current, the command is disabled, so a press
        // that reaches here anyway says nothing.
        if self.model.workspace.content.active_view_type() == Some(crate::state::ViewType::Symbol) {
            cycle_active_symbol_pin_finding(self, step);
            return;
        }
        let Some(result) = &self.model.design_checks.drc_results else {
            return;
        };
        if self.model.design_checks.drc_checked_version != self.model.schematic.topology_version() {
            return;
        }

        // What the published findings are called, in the order the result holds
        // them. Read rather than derived here: the store is where a finding's
        // identity is minted, and a second derivation of it is a second identity.
        let identities = self.model.canvas_finding_identities();
        // Owned snapshot of the anchored findings so the borrows drop before
        // the selection/viewport mutations below.
        let mut anchored: Vec<AnchoredFinding> = result
            .violations()
            .iter()
            .enumerate()
            .filter_map(|(ordinal, violation)| {
                location_anchor(self.model, &violation.location).map(|anchor| AnchoredFinding {
                    severity: violation.severity,
                    identity: identities.get(ordinal).copied(),
                    anchor,
                    message: violation.message.clone(),
                })
            })
            .collect();
        if anchored.is_empty() {
            self.wb
                .prompt("No finding has a place on the canvas; Problems lists them.");
            return;
        }
        // Worst first; stable within a severity.
        anchored.sort_by_key(|finding| std::cmp::Reverse(finding.severity));

        let len = anchored.len() as isize;
        // Where the tour stands is wherever the current finding sits in it. A
        // selection made on the grid — or on a finding this tour cannot visit,
        // such as a netlist error — therefore does not strand the tour: it starts
        // from the worst finding, which is where it starts from a cold session.
        let standing = self
            .model
            .diagnostics
            .current_finding()
            .and_then(|current| {
                anchored
                    .iter()
                    .position(|found| found.identity == Some(current))
            });
        let index = match standing {
            // First jump lands on the worst finding, not the second one.
            None if step >= 0 => 0,
            None => (len - 1) as usize,
            Some(current) => ((current as isize + step).rem_euclid(len)) as usize,
        };

        let found = anchored.swap_remove(index);
        // A finding with no published record leaves nothing current rather than
        // leaving the previous finding standing, which the tour has just left.
        self.model.diagnostics.set_current_finding(found.identity);
        self.navigate_to_log_anchor(found.anchor);
        self.wb.prompt(format!(
            "Finding {}/{} — {} · {}",
            index + 1,
            len,
            found.severity.display_name(),
            found.message,
        ));
    }

    /// [`bump_active_schematic_epoch`] over these parts.
    fn bump_active_schematic_epoch(&mut self) {
        bump_active_schematic_epoch(self.restore.symbol, self.model, self.wb);
    }

    /// Restate the active cell view's check projection under the runs'
    /// facts.
    fn refresh_active_design_check_projection(&mut self) {
        let facts = self.runs.slot_facts();
        self.model.refresh_active_design_check_projection(facts);
    }
}

/// Why `reference` cannot be opened: the library does not hold it.
fn view_not_in_library(reference: &CellViewRef) -> String {
    format!(
        "{} is not in the library, so it cannot be opened.",
        reference.display_path()
    )
}

/// One finding the tour can visit: what it is called, how bad it is, where it
/// is, and what it says.
struct AnchoredFinding {
    severity: DrcSeverity,
    /// What the store calls it, where the checks published a record for it.
    identity: Option<uuid::Uuid>,
    anchor: crate::diagnostics::LogAnchor,
    message: String,
}
