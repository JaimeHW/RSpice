//! Who uses the part in hand, in every cell view of the project: named with
//! where each is drawn, gone to by its name, given another model together,
//! and said before the file that holds the part goes.

#![cfg(not(target_arch = "wasm32"))]

use super::*;
use rspice_app_design::workbench::app::dialogs::selection::shared_properties::apply_model_to_instances;
use rspice_app_models::workbench::surfaces::workspace::SourceKey;
use rspice_app_state::state::{Cell, CellViewRef, View, ViewType};
use rspice_app_state::workbench::app_state::cell_usage::DRAWING_WALKS;
use rspice_app_state::workbench::workspace::Workspace;

fn transistor(id: u64, name: &str, model: &str) -> Component {
    Component::new(id, ComponentType::Nmos, Point::new(200 * id as i32, 80))
        .with_name_value(name, model)
}

/// A project reading the cards `nch` and `nch_lp`, whose drawing in the
/// editor holds `M1` and whose cell `amp`, which no drawing places, holds
/// `M3` and `M4`, every one an `nch`. The page shows `nch`.
fn two_cell_views() -> (ModelsStudio, CellViewRef) {
    let mut app = RSpiceApp::test_instance();
    let model = &mut app.state.model;
    model.model_library_manager.clear();
    model
        .model_library_manager
        .load_library_bytes(
            "alpha.lib",
            b".model nch NMOS (LEVEL=1 VTO=0.7)\n.model nch_lp NMOS (LEVEL=1 VTO=0.9)\n".to_vec(),
            None,
        )
        .expect("the model file reads");
    model.schematic.document_mut_for_test().components = vec![transistor(1, "M1", "nch")];
    model.schematic.init_undo_history();
    let library = model.workspace.content.active_view.library.clone();
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    model
        .library_manager
        .get_library_mut(&library)
        .expect("the project's library")
        .add_cell(cell);
    let amp = CellViewRef::new(library, "amp", "schematic");
    let mut drawing = rspice_design::schematic::owned::Schematic::default();
    drawing.document_mut_for_test().components =
        vec![transistor(1, "M3", "nch"), transistor(2, "M4", "nch")];
    model
        .workspace
        .content
        .schematic_buffers
        .insert(amp.key(), drawing);
    app.state.workbench.activate(Workspace::Models);
    let workspace = &mut app.state.models.workspace;
    workspace.scope = SourceKey::File("alpha".to_owned());
    workspace.selected = Some("alpha\u{1f}nch".to_owned());
    (ModelsStudio::open(app), amp)
}

fn paints(studio: &ModelsStudio, words: &str) -> bool {
    studio.painted.iter().any(|(text, _)| text.contains(words))
}

/// The models `cell_view`'s components name, in document order.
fn models_in(studio: &ModelsStudio, cell_view: &CellViewRef) -> Vec<String> {
    studio
        .app
        .state
        .model
        .drawing(cell_view)
        .expect("the project has the cell view")
        .document
        .components
        .iter()
        .filter_map(rspice_app_state::state::explicit_component_model)
        .collect()
}

/// A name under Used by goes to that component: Design opens on the cell
/// view it is drawn in, which no drawing places, with it selected and the
/// canvas centred on it.
#[test]
fn a_user_in_another_cell_view_is_gone_to_by_its_name() {
    let (mut studio, amp) = two_cell_views();
    assert!(paints(&studio, "in amp"), "{:#?}", studio.painted);

    studio.click(|label| label == "M4");

    let state = &studio.app.state;
    assert_eq!(state.workbench.workspace, Workspace::Design);
    assert_eq!(state.model.workspace.content.active_view, amp);
    let editor = &state.model.schematic.session.editor;
    assert!(editor.selection.has_component(2));
    assert_eq!(editor.center_request, Some(Point::new(400, 80)));
}

/// Replace with… gives every user another model, whichever cell view it is
/// drawn in, from its button or its command, and one Undo, taken on the
/// Models page, gives each its own back.
#[test]
fn one_undo_takes_a_replacement_back_in_every_cell_view() {
    use rspice_app_models::workbench::models::commands::ModelsCommand;

    let (mut studio, amp) = two_cell_views();
    let top = studio.app.state.model.workspace.content.active_view.clone();
    studio.click(|label| label == "Replace with\u{2026}");
    let picker = &mut studio.app.state.design.selection_model.picker;
    assert!(picker.open, "Choose model… opens over the parts");
    picker.open = false;
    studio
        .app
        .execute_command_key(ModelsCommand::ReplaceModel.key());
    let state = &mut studio.app.state;
    assert!(
        state.design.selection_model.picker.open,
        "the command opens it over the same parts"
    );

    let changed = apply_model_to_instances(
        &state.design.selection_model,
        &state.design.property_registry,
        &mut state.model,
        &mut state.workbench,
        "alpha",
        "nch_lp",
    )
    .expect("every transistor takes the model");

    assert_eq!(changed, 3);
    assert_eq!(models_in(&studio, &top), ["nch_lp"]);
    assert_eq!(models_in(&studio, &amp), ["nch_lp", "nch_lp"]);

    studio.app.execute_command_key(
        rspice_app_workbench::workbench::framework::command_registry::ids::UNDO,
    );

    assert_eq!(models_in(&studio, &top), ["nch"]);
    assert_eq!(models_in(&studio, &amp), ["nch", "nch"]);
}

/// Removing a model file names every component that uses a part of it first,
/// with the cell view it is drawn in.
#[test]
fn removing_a_file_names_its_users_in_every_cell_view() {
    let (mut studio, _) = two_cell_views();
    studio.app.state.models.workspace.removing = Some("alpha".to_owned());
    studio.pass(Vec::new());
    studio.pass(Vec::new());

    assert!(
        paints(&studio, "nch: M1  \u{b7}  M3, M4 in amp"),
        "{:#?}",
        studio.painted
    );
}

/// The page walks the project's drawings when one of them changes, and not
/// on a frame in which none does.
#[test]
fn an_idle_frame_of_the_page_walks_no_drawing() {
    let (mut studio, amp) = two_cell_views();
    DRAWING_WALKS.with(|walks| walks.set(0));
    studio.pass(Vec::new());
    assert_eq!(DRAWING_WALKS.with(std::cell::Cell::get), 0);

    studio
        .app
        .state
        .model
        .workspace
        .content
        .schematic_buffers
        .get_mut(&amp.key())
        .expect("amp is drawn")
        .document_mut_for_test()
        .components
        .push(transistor(3, "M12", "nch"));
    studio.pass(Vec::new());
    assert!(studio.announces(|label| label == "M12"));
}
