//! Showing one placed instance, or one net, on the drawing it is in.
//!
//! Several lists name an instance that is somewhere else — the Studio's
//! Excitations ledger, the Stimulus Library's adopter cards — and every one of
//! them owes the reader the same transaction: show the design, select the
//! instance, and centre the view on it. Arriving at a selected but off-screen
//! instance is the one outcome that reads as a broken link, and a second
//! spelling of this is how one surface came to select without centring.
//!
//! An instance drawn inside another occurrence, at any depth, is shown by
//! descending to that occurrence first. Selection is a transaction against
//! the buffer on screen and a component id is unique only inside one, so the
//! instance is selected only once the session stands on its occurrence; the
//! descent itself is the hierarchy's own, which this tier cannot reach, so it
//! is asked for and taken straight after the call.
//!
//! A component a list names by its drawing, as the Models page names the
//! users of a model, may be in a cell view no occurrence of the test in front
//! reaches. That cell view is opened by itself.

use crate::state::{CellViewRef, InstancePath};
use crate::workbench::app_state::Model;
use crate::workbench::framework::requests::{ShowOnSchematic, ShowPlacedInstance};
use crate::workbench::state::{WorkbenchSession, Workspace};

/// Show the design with this instance selected and centred, on the sheet
/// that draws it, in whatever occurrence it is drawn.
pub fn placed_instance_in(
    model: &Model,
    wb: &mut WorkbenchSession,
    occurrence: Option<&InstancePath>,
    component_id: u64,
) {
    wb.activate(Workspace::Design);
    match occurrence.filter(|_| !reaches_in(model, occurrence)) {
        Some(occurrence) => wb.outbox.push(ShowPlacedInstance {
            occurrence: occurrence.clone(),
            component_id,
        }),
        None => placed_instances_here(model, wb, &[component_id]),
    }
}

/// Show the design with these instances of the drawing in front selected,
/// centred on the first of them, on the sheet that draws it.
pub fn placed_instances_here(model: &Model, wb: &mut WorkbenchSession, component_ids: &[u64]) {
    wb.activate(Workspace::Design);
    if let Some(place) = place_in_front(model, component_ids) {
        wb.outbox.push(place);
    }
}

/// Where the drawing in front shows these components: all of them selected,
/// centred on the first, on the sheet that draws it. `None` when the drawing
/// no longer has the first. Every list that shows a part of the drawing in
/// front arrives through this, so none selects a part on a sheet that is not
/// in view.
#[must_use]
pub fn place_in_front(model: &Model, component_ids: &[u64]) -> Option<ShowOnSchematic> {
    let first = *component_ids.first()?;
    let point = model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == first)?
        .pos;
    let mut selection = rspice_design::schematic::selection::Selection::default();
    for id in component_ids {
        selection.select_component(*id);
    }
    Some(ShowOnSchematic {
        cell_view: model.workspace.content.active_schematic_reference(),
        sheet: model.sheet_drawing(first),
        point,
        selection,
    })
}

/// Show the design with the component `id` of the drawing of `cell_view`
/// selected and centred on the sheet that draws it, opening that cell view
/// first, whether or not any occurrence reaches it. `name` is what the list
/// asking calls the component, which the status line says when the drawing no
/// longer has it.
pub fn component_drawn_in(
    model: &Model,
    wb: &mut WorkbenchSession,
    cell_view: &CellViewRef,
    id: u64,
    name: &str,
) {
    let Some(component) = model.component_drawn_in(cell_view, id) else {
        wb.prompt_warning(format!("{name} is not in {} any more.", cell_view.cell));
        return;
    };
    let sheet = model
        .workspace
        .content
        .design_management
        .sheet_catalog(&cell_view.key())
        .filter(|catalog| catalog.sheets().len() > 1)
        .and_then(|catalog| catalog.sheet_for_object(id));
    let mut selection = rspice_design::schematic::selection::Selection::default();
    selection.select_component(id);
    wb.outbox.push(ShowOnSchematic {
        cell_view: cell_view.clone(),
        sheet,
        point: component.pos,
        selection,
    });
}

/// Show the design with the net of this name selected, lit and centred on
/// the cell view on screen. Whether that cell view has a net of the name.
pub fn named_net_in(model: &mut Model, wb: &mut WorkbenchSession, name: &str) -> bool {
    wb.activate(Workspace::Design);
    model.show_design_net(name)
}

/// Whether the buffer on screen is the one this occurrence of the design the
/// open test simulates names: the same path in a tab of another design is
/// another sheet.
///
/// `None` is the reading a single-sheet walk produces, which is by definition
/// the sheet in front of the reader. Every verb that edits one instance asks
/// this first, because the component id it holds means nothing anywhere else.
#[must_use]
pub fn reaches_in(model: &Model, occurrence: Option<&InstancePath>) -> bool {
    occurrence.is_none_or(|occurrence| {
        let content = &model.workspace.content;
        *occurrence == content.occurrence_path()
            && content
                .occurrence_root()
                .key()
                .eq_ignore_ascii_case(&model.plan_root_reference().key())
    })
}
