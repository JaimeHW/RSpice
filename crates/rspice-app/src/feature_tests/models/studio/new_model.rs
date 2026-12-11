//! Models › New model on the running application: the type picked first,
//! the card created writing no parameter, so each stands at the engine's
//! own default, and opened in the model editor.

use crate::feature_tests::replay::{Control, Replay};
use egui::accesskit::Role;

/// Press the one control announced as `label` that `which` picks.
fn press(replay: &mut Replay, label: &str, which: impl Fn(&Control) -> bool) {
    let shown = replay.frames(Vec::new());
    let found = shown
        .iter()
        .filter(|control| control.label == label && which(control))
        .collect::<Vec<_>>();
    let [control] = found.as_slice() else {
        panic!(
            "expected one control named {label:?}, found {}; the controls are {:?}",
            found.len(),
            shown
                .iter()
                .map(|control| (control.role, control.label.as_str()))
                .collect::<Vec<_>>()
        );
    };
    let at = control.center;
    replay.press_at(at);
}

/// Models › New model, from the command palette as a hand runs it: pick
/// `kind` from the Type list, name the card `name`, press Create.
fn create_model(replay: &mut Replay, kind: &str, name: &str) {
    replay.choose_command("New model");
    assert!(
        replay.app.state.models.workspace.creating.is_some(),
        "New model opened no dialog"
    );
    // The parts bar has a Type list of its own, which shows every type;
    // the dialog's starts on a diode.
    press(replay, "Type", |control| {
        control.role == Role::ComboBox && control.value == "Diode"
    });
    // The closed field names the type chosen; the open list, each choice.
    press(replay, kind, |control| control.role != Role::ComboBox);
    replay.click("Name", Role::TextInput);
    replay.type_text(name);
    replay.click("Create", Role::Button);
    assert!(
        replay.app.state.models.workspace.creating.is_none(),
        "Create left the dialog open"
    );
}

/// An NMOS made through New model opens in the editor as a card that writes
/// no parameter, so it is the engine's level-1 device at its own defaults:
/// the Parameters tab lists the type's parameters, each at its default.
#[test]
fn a_new_nmos_opens_in_the_editor_at_the_engines_defaults() {
    let mut replay = Replay::new();
    replay.app.state.model.model_library_manager.clear();
    create_model(&mut replay, "N-channel MOSFET", "nnew");

    let workspace = &replay.app.state.models.workspace;
    let edit = workspace
        .editing
        .as_ref()
        .expect("Create opens the card in the model editor");
    assert!(workspace.editor_shown, "the page turns to the editor");
    assert_eq!(edit.name, "nnew");
    assert_eq!(edit.text.to_string(), ".model nnew NMOS()");
    assert!(edit.new && !edit.read_only, "the card is new and editable");

    let shown = replay.frames(Vec::new());
    let tab = shown
        .iter()
        .find(|control| control.role == Role::Tab && control.label.starts_with("Parameters"))
        .unwrap_or_else(|| {
            panic!(
                "the editor has no Parameters tab; the tabs are {:?}",
                shown
                    .iter()
                    .filter(|control| control.role == Role::Tab)
                    .map(|control| control.label.as_str())
                    .collect::<Vec<_>>()
            )
        })
        .center;
    let shown = replay.press_at(tab);
    let defaults = rspice_core::library::device_model_defaults("NMOS").expect("the NMOS type");
    let rows = shown
        .iter()
        .filter(|control| control.role == Role::Row)
        .filter_map(|control| control.label.strip_prefix("Parameter: "))
        .collect::<Vec<_>>();
    assert!(
        rows.len() >= 10,
        "the Parameters tab lists the type's parameters: {rows:?}"
    );
    for row in rows {
        let name = row.split(',').next().unwrap_or(row);
        assert!(
            defaults
                .parameters
                .iter()
                .any(|parameter| parameter.name.eq_ignore_ascii_case(name)),
            "{name} is not a parameter of the engine's NMOS"
        );
        assert!(
            row.contains("Value: \u{2014}"),
            "the card writes no {name}, so it stands at its default: {row}"
        );
    }
}
