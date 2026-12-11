//! The Models workspace along the browser qualification's Models path,
//! replayed through whole frames of the application: the parts table's rows
//! pressed where their announcements say they are and walked with the arrow
//! keys.

use egui::accesskit::Role;
use egui::{Key, Modifiers};

use crate::feature_tests::replay::{Control, Replay};

/// A library of forty diode cards: more than the parts table shows at once,
/// so walking it scrolls.
fn discretes() -> rspice_app_state::state::model_library::ModelLibrary {
    use rspice_app_state::state::model_library::{DeviceModel, ModelLibrary, ModelType};
    let mut library = ModelLibrary::new("Discretes");
    for number in 4000..4040 {
        let mut card = DeviceModel::new(format!("D1N{number}"), ModelType::Diode);
        card.spice_type = Some("D".to_owned());
        library.add_model(card);
    }
    library
}

/// The part a row of the parts table is, read from its announcement:
/// `D1N4002` from "Name: D1N4002, What it is: Diode, …".
fn part_of(control: &Control) -> Option<&str> {
    if control.role != Role::Row {
        return None;
    }
    let rest = control.label.strip_prefix("Name: ")?;
    Some(rest.split(',').next().unwrap_or(rest))
}

/// The part in hand, by its name.
fn selected(replay: &Replay) -> Option<String> {
    replay
        .app
        .state
        .models
        .workspace
        .selected
        .as_deref()
        .and_then(|key| key.rsplit('\u{1f}').next())
        .map(str::to_owned)
}

/// A row of the parts table pressed at the centre of its announced bounds
/// takes the selection and the keyboard, and the arrow keys then walk the
/// table a row at a time, past the rows it first showed.
#[test]
fn the_arrow_keys_walk_the_catalog_from_a_pressed_row() {
    let mut replay = Replay::new();
    replay
        .app
        .state
        .model
        .model_library_manager
        .add_library(discretes());
    replay.frames(Vec::new());
    replay.choose_command_under("Models", "Tools");
    let shown = replay.frames(Vec::new());
    let order: Vec<String> = shown
        .iter()
        .filter_map(part_of)
        .map(str::to_owned)
        .collect();
    assert!(
        order.iter().filter(|part| part.starts_with("D1N")).count() >= 3,
        "the parts table shows the library's rows: {order:?}"
    );

    let row = shown
        .iter()
        .find(|control| part_of(control) == Some("D1N4002"))
        .expect("D1N4002 has a row")
        .center;
    replay.press_at(row);
    assert_eq!(
        selected(&replay).as_deref(),
        Some("D1N4002"),
        "the pressed row did not take the selection"
    );
    let at = order
        .iter()
        .position(|part| part == "D1N4002")
        .expect("the pressed row is listed");
    replay.key(Key::ArrowDown, Modifiers::NONE);
    assert_eq!(
        selected(&replay).as_deref(),
        Some(order[at + 1].as_str()),
        "the down arrow moved the selection to the next row"
    );
    replay.key(Key::ArrowUp, Modifiers::NONE);
    replay.key(Key::ArrowUp, Modifiers::NONE);
    assert_eq!(
        selected(&replay).as_deref(),
        Some(order[at - 1].as_str()),
        "the up arrow moved it back past the pressed row"
    );

    // Walking on past the last row the table first showed scrolls the rest in.
    for _ in 0..order.len() {
        replay.key(Key::ArrowDown, Modifiers::NONE);
    }
    let last = selected(&replay).expect("a row is selected");
    let shown = replay.frames(Vec::new());
    assert!(
        shown
            .iter()
            .any(|control| part_of(control) == Some(last.as_str())),
        "the selected row {last:?} is on screen"
    );
    assert!(
        !order.contains(&last),
        "the arrows stopped at {last:?}, inside the rows first shown {order:?}"
    );
}
