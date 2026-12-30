//! App-owned form, source validation and arming for bus-tap placement.

use crate::state::Tool;
use crate::ui::widgets::{CommandForm, DialogChoice};
use crate::workbench::app_state::Model;
use egui::Context;
use rspice_schematic_editor::{
    bus_tap_placement::{self, DraftValidation},
    requests::EditorRequestSource,
    session::bus::PendingBusTapPlacement,
};

/// Retained, isolated draft for the bus-tap placement transaction. The parsed
/// electrical contract is not published to the schematic until the primary
/// action validates every field.
#[derive(Debug, Clone, Default)]
pub struct BusTapDialogState {
    pub open: bool,
    pub fields: rspice_schematic_editor::bus_tap_placement::BusTapFields,
    pub source: Option<rspice_schematic_editor::requests::EditorRequestSource>,
}

impl BusTapDialogState {
    /// `bus` is the declaration the pointer or the sheet leaves no doubt
    /// about, or empty. Nothing else is prefilled: a sample written into a
    /// field is a tap the reader never asked for.
    pub fn open(
        &mut self,
        source: rspice_schematic_editor::requests::EditorRequestSource,
        bus: String,
    ) {
        *self = Self {
            open: true,
            fields: rspice_schematic_editor::bus_tap_placement::BusTapFields {
                bus,
                ..Default::default()
            },
            source: Some(source),
        };
    }

    pub fn close(&mut self) {
        *self = Self::default();
    }
}

const TITLE: &str = "Place bus tap";
const PRIMARY: &str = "Place";
const DESCRIPTION: &str = "Connect one bit or a range of a bus.";

/// Draw the bus-tap form over its draft and the model it arms.
pub(in crate::workbench) fn render_bus_tap_dialog(
    dialog: &mut BusTapDialogState,
    model: &mut Model,
    ctx: &Context,
) {
    if !dialog.open {
        return;
    }

    let validation = match placement_source(dialog, model) {
        Ok(_) => dialog.fields.validate(),
        Err(message) => DraftValidation::Invalid(message),
    };
    let fields = &mut dialog.fields;
    let choice = CommandForm::new(TITLE, PRIMARY)
        .describe(DESCRIPTION)
        .primary_enabled(validation.can_commit())
        .status(validation.status())
        .show(ctx, |rows| {
            bus_tap_placement::show(rows, &validation, fields)
        });

    match choice {
        DialogChoice::Primary => {
            // The footer follows the body in the same immediate-mode
            // frame. Re-parse the post-edit draft so Enter can never
            // publish the prior frame's valid contract after a field was
            // changed to an invalid value.
            if let Ok(source) = placement_source(dialog, model)
                && let DraftValidation::Valid(pending) = dialog.fields.validate()
            {
                let placement = PendingBusTapPlacement::new(pending, source.clone());
                model.schematic.session.editor.pending_bus_tap = Some(placement);
                model.schematic.arm_tool(Tool::BusTap);
                dialog.close();
            }
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            dialog.close();
        }
        DialogChoice::None | DialogChoice::Secondary => {}
    }
}

/// Open the form on the bus the pointer rests on, else on the sheet's only
/// bus. `pointer` is where the canvas last saw the pointer, in grid steps,
/// or `None` when it is off the canvas.
pub fn open_bus_tap(dialog: &mut BusTapDialogState, model: &Model, pointer: Option<(f64, f64)>) {
    let source = crate::workbench::app::schematic_editor_request_source(model);
    let bus = bus_under_pointer(model, pointer).unwrap_or_else(|| sole_declared_bus(model));
    dialog.open(source, bus);
}

/// The declaration of the bus the pointer rests on, within the reach the
/// armed tool gives a click: Place bus tap asked with the pointer on a bus
/// is asked about that bus, as KiCad's keys act on what is under the
/// pointer.
fn bus_under_pointer(model: &Model, pointer: Option<(f64, f64)>) -> Option<String> {
    let (x, y) = pointer?;
    let schematic = &model.schematic;
    let grid = f64::from(schematic.document().grid_size.max(1));
    let at = crate::state::Point::new((x * grid).round() as i32, (y * grid).round() as i32);
    let reach = (6.0 / schematic.session.editor.zoom.max(0.1)).ceil() as i32;
    let buses = schematic
        .document()
        .buses
        .iter()
        .filter(|bus| {
            crate::schematic::view::sheet_visibility::object_is_on_active_sheet(model, bus.id)
        })
        .cloned()
        .collect::<Vec<_>>();
    let hit = rspice_schematic_editor::view::drawing::nearest_bus_hit(&buses, at, reach)?;
    buses
        .iter()
        .find(|bus| bus.id == hit.bus_id)?
        .declaration
        .as_ref()
        .map(ToString::to_string)
}

/// The bus a tap starts from when the active sheet leaves no doubt: the one
/// declaration it draws. A bus on another sheet is not on the page the tap
/// goes on, so it neither fills the field nor makes a second choice.
///
/// A sample value written into the field — this form opened holding
/// `DATA[15:0]` — is a tap on a bus the design may not have, placed by a
/// reader who pressed Enter. One declared bus is not a sample; it is the only
/// answer. Anything else starts empty, with the shape of a declaration as the
/// field's hint.
fn sole_declared_bus(model: &Model) -> String {
    let mut declarations = model
        .schematic
        .document()
        .buses
        .iter()
        .filter(|bus| {
            crate::schematic::view::sheet_visibility::object_is_on_active_sheet(model, bus.id)
        })
        .filter_map(|bus| bus.declaration.as_ref().map(ToString::to_string))
        .collect::<Vec<_>>();
    declarations.sort();
    declarations.dedup();
    match declarations.as_slice() {
        [only] => only.clone(),
        _ => String::new(),
    }
}

pub fn placement_source<'a>(
    dialog: &'a BusTapDialogState,
    model: &Model,
) -> Result<&'a EditorRequestSource, String> {
    if model.drawing_in_front_read_only() {
        return Err("The active schematic is read-only.".to_owned());
    }
    let source = dialog
        .source
        .as_ref()
        .ok_or_else(|| "Open Place bus tap again from the bus.".to_owned())?;
    if source != &crate::workbench::app::schematic_editor_request_source(model) {
        return Err(
            "The drawing changed while Place bus tap was open. Open it again from the bus."
                .to_owned(),
        );
    }
    Ok(source)
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;
    #[cfg(test)]
    use crate::state::BusTapOrientation;
    #[cfg(test)]
    use crate::workbench::design::test_host::DesignTestHost;

    /// Draw the form as its dialog step does.
    pub fn render(dialog: &mut BusTapDialogState, model: &mut Model, ctx: &Context) {
        render_bus_tap_dialog(dialog, model, ctx);
    }

    #[cfg(test)]
    fn test_source() -> EditorRequestSource {
        crate::workbench::app::schematic_editor_request_source(&DesignTestHost::default())
    }

    pub fn key_event(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn opening_captures_the_source_and_closing_releases_it() {
        let mut draft = BusTapDialogState::default();
        let source = test_source();
        draft.open(source.clone(), String::new());

        assert!(draft.open);
        assert_eq!(draft.source.as_ref(), Some(&source));
        assert_eq!(draft.fields.orientation, BusTapOrientation::Automatic);
        draft.close();
        assert!(draft.source.is_none());
        let mut next = source;
        next.document_epoch += 1;
        draft.open(next.clone(), String::new());
        assert_eq!(draft.source.as_ref(), Some(&next));
    }

    /// The Bus field starts with the one declaration the page being edited
    /// draws: a bus on another sheet neither fills it nor counts as a second
    /// choice.
    #[test]
    fn the_bus_field_starts_with_the_one_bus_the_active_sheet_draws() {
        use crate::state::{BusDeclaration, Point, SheetDefinition};
        let mut state = DesignTestHost::default();
        let declared = |state: &mut DesignTestHost, declaration: &str, y: i32| {
            state
                .model
                .schematic
                .add_bus(
                    vec![Point::new(0, y), Point::new(120, y)],
                    Some(BusDeclaration::parse(declaration).unwrap()),
                )
                .unwrap()
        };
        let data = declared(&mut state, "DATA[7:0]", 0);
        let key = state
            .model
            .workspace
            .content
            .active_schematic_reference()
            .key();
        let first = state
            .model
            .workspace
            .content
            .design_management
            .bootstrap_for_cell_view(&key, "Sheet 1", [data])
            .unwrap();
        let catalog = state
            .model
            .workspace
            .content
            .design_management
            .sheet_catalog_mut(&key)
            .unwrap();
        let second = catalog
            .create_sheet(
                SheetDefinition {
                    name: "Sheet 2".to_owned(),
                },
                Some(first),
            )
            .unwrap();
        catalog.set_active(second).unwrap();
        let mut dialog = BusTapDialogState::default();
        let mut opened = |state: &DesignTestHost| {
            open_bus_tap(&mut dialog, &state.model, None);
            dialog.fields.bus.clone()
        };

        assert_eq!(opened(&state), "", "the second sheet draws no bus");

        let addr = declared(&mut state, "ADDR[3:0]", 40);
        let catalog = state
            .model
            .workspace
            .content
            .design_management
            .sheet_catalog_mut(&key)
            .unwrap();
        catalog
            .assign_objects(catalog.revision(), second, [addr])
            .unwrap();
        assert_eq!(opened(&state), "ADDR[3:0]");

        state
            .model
            .workspace
            .content
            .design_management
            .sheet_catalog_mut(&key)
            .unwrap()
            .set_active(first)
            .unwrap();
        assert_eq!(opened(&state), "DATA[7:0]");
    }
}
