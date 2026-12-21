//! The lists of parts over a project whose model files hold thousands: a
//! frame that changes nothing works out no list again, and what changes one
//! shows on the next frame.

use crate::feature_tests::replay::{Control, Replay};
use egui::accesskit::Role;
use rspice_app_state::state::ComponentType;
use rspice_app_state::state::model_library::{DeviceModel, ModelLibrary, ModelType};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::app::dialogs::choose_model::{
    ChooseModelState, render_choose_model,
};
use rspice_app_workbench::workbench::app::parts_table::PARTS_LISTED;
use rspice_ui_kit::raster::HeadlessContext as _;

const IDLE_FRAMES: usize = 10;

/// Lists worked out on this thread since the last call.
fn listed() -> usize {
    PARTS_LISTED.with(|listed| listed.replace(0))
}

/// A vendor's file of 3,000 cards, NPNs and diodes in turn.
fn vendor() -> ModelLibrary {
    let mut library = ModelLibrary::new("vendor");
    for number in 0..1_500 {
        for (prefix, kind, spice) in [("QN", ModelType::Npn, "NPN"), ("D", ModelType::Diode, "D")] {
            let mut card = DeviceModel::new(format!("{prefix}{number:04}"), kind);
            card.spice_type = Some(spice.to_owned());
            library.add_model(card);
        }
    }
    library
}

/// Whether the parts table lists `part`.
fn lists(shown: &[Control], part: &str) -> bool {
    shown.iter().any(|control| {
        control.role == Role::Row && control.label.starts_with(&format!("Name: {part},"))
    })
}

#[test]
fn an_idle_frame_lists_no_part_again_and_a_change_shows_at_once() {
    let mut replay = Replay::new().sized(egui::vec2(1600.0, 900.0));
    let manager = &mut replay.app.state.model.model_library_manager;
    manager.clear();
    manager.add_library(vendor());
    replay.app.state.workbench.activate(Workspace::Models);
    assert!(lists(&replay.frames(Vec::new()), "D0000"));
    listed();
    for _ in 0..IDLE_FRAMES {
        replay.frame(Vec::new());
    }
    assert_eq!(listed(), 0, "an idle frame lists no part");

    replay.app.state.models.workspace.filter = "qn0042".to_owned();
    let found = replay.frames(Vec::new());
    assert!(lists(&found, "QN0042") && !lists(&found, "D0000"));
    assert_eq!(listed(), 1, "a filter is answered once");

    let library = replay
        .app
        .state
        .model
        .model_library_manager
        .get_library_mut("vendor")
        .expect("the vendor's file");
    let mut card = library.models.remove("QN0042").expect("the card");
    library.top_level_models.remove("QN0042");
    card.name = "QN0042A".to_owned();
    library.add_model(card);
    let found = replay.frames(Vec::new());
    assert!(lists(&found, "QN0042A") && !lists(&found, "QN0042"));
    // The parts beside the part in hand stand as wide as every part the
    // scope lists needs, whatever is typed, so those are listed once more
    // to be measured.
    assert_eq!(listed(), 2, "a card renamed is listed once, and once whole");
    for _ in 0..IDLE_FRAMES {
        replay.frame(Vec::new());
    }
    assert_eq!(listed(), 0, "an idle frame after a change lists no part");
}

/// A part of the design renamed gives the parts their users again and
/// lists no part again: the list reads its rows from the index as it
/// stands, and shows what the design uses of them.
#[test]
fn a_rename_in_the_drawing_lists_no_part_again() {
    let mut replay = Replay::new().sized(egui::vec2(1600.0, 900.0));
    let model = &mut replay.app.state.model;
    model.model_library_manager.clear();
    model.model_library_manager.add_library(vendor());
    let mut part = rspice_app_state::state::Component::new(
        1,
        ComponentType::Diode,
        rspice_app_state::state::Point::new(0, 0),
    )
    .with_name_value("D1", "D0001");
    part.params = "model_library=vendor".to_owned();
    model.schematic.document_mut_for_test().components = vec![part];
    replay.app.state.workbench.activate(Workspace::Models);
    assert!(lists(&replay.frames(Vec::new()), "D0000"));
    listed();

    let document = replay.app.state.model.schematic.document_mut_for_test();
    document.components[0].name = "D2".to_owned();
    replay.frames(Vec::new());
    assert_eq!(listed(), 0, "a rename lists no part again");
    let index = replay.app.state.model.parts_index();
    let users = index
        .parts
        .iter()
        .find(|part| part.name == "D0001")
        .map(|part| part.used_by.len());
    assert_eq!(users, Some(1));

    // A second user changes a count the table sorts by: the rows stand,
    // and the count changes.
    let mut second = rspice_app_state::state::Component::new(
        2,
        ComponentType::Diode,
        rspice_app_state::state::Point::new(80, 0),
    )
    .with_name_value("D3", "D0001");
    second.params = "model_library=vendor".to_owned();
    let document = replay.app.state.model.schematic.document_mut_for_test();
    document.components.push(second);
    replay.frames(Vec::new());
    assert_eq!(listed(), 0, "a part placed lists no part again");
}

/// Choose model… lists the cards the part can take once, for as long as it
/// is open and nothing is typed.
#[test]
fn choose_model_lists_its_models_once() {
    let mut app = crate::workbench::RSpiceApp::test_instance();
    let model = &mut app.state.model;
    model.model_library_manager.clear();
    model.model_library_manager.add_library(vendor());
    let index = model.parts_index();
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut state = ChooseModelState::default();
    state.open_for("Q1", ComponentType::NpnBjt, None, None);
    listed();
    for _ in 0..IDLE_FRAMES {
        let _ = ctx.run_headless(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx().clone();
            let manager = &model.model_library_manager;
            let _ = render_choose_model(&ctx, &mut state, &index, manager);
        });
    }
    assert_eq!(listed(), 1);
}
