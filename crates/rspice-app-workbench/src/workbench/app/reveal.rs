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

use crate::state::InstancePath;
use crate::workbench::app_state::Model;
use crate::workbench::framework::requests::ShowPlacedInstance;
use crate::workbench::state::{WorkbenchSession, Workspace};

/// Show the design with this instance selected and centred, over the parts
/// it reads and writes, in whatever occurrence it is drawn.
pub fn placed_instance_in(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    occurrence: Option<&InstancePath>,
    component_id: u64,
) {
    wb.activate(Workspace::Design);
    if let Some(occurrence) = occurrence.filter(|_| !reaches_in(model, occurrence)) {
        wb.outbox.push(ShowPlacedInstance {
            occurrence: occurrence.clone(),
            component_id,
        });
        return;
    }
    let position = model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
        .map(|component| component.pos);
    model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(component_id);
    model.schematic.session.editor.net_highlight.clear();
    model.schematic.session.editor.center_request = position;
}

/// Show the design with the net of this name selected, lit and centred on
/// the cell view on screen. Whether that cell view has a net of the name.
pub fn named_net_in(model: &mut Model, wb: &mut WorkbenchSession, name: &str) -> bool {
    wb.activate(Workspace::Design);
    model.show_design_net(name)
}

/// Whether the buffer on screen is the one this occurrence names.
///
/// `None` is the reading a single-sheet walk produces, which is by definition
/// the sheet in front of the reader. Every verb that edits one instance asks
/// this first, because the component id it holds means nothing anywhere else.
#[must_use]
pub fn reaches_in(model: &Model, occurrence: Option<&InstancePath>) -> bool {
    occurrence.is_none_or(|occurrence| *occurrence == model.workspace.content.occurrence_path())
}
