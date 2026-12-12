//! Undo and Redo while a model is being edited step the model's own history,
//! from the keyboard and from the Edit menu, whichever tab is open.

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use rspice_app_models::workbench::surfaces::workspace::open_new_card;
use rspice_app_state::workbench::workspace::Workspace;

use crate::feature_tests::replay::Replay;

/// The text of the model being edited.
fn text(replay: &Replay) -> String {
    let edit = replay.app.state.models.workspace.editing.as_ref();
    edit.expect("a model is open").text.to_string()
}

#[test]
fn undo_steps_the_model_being_edited_from_every_tab() {
    let mut replay = Replay::new().sized(egui::vec2(1600.0, 900.0));
    let state = &mut replay.app.state;
    state.workbench.activate(Workspace::Models);
    open_new_card(&mut state.models.workspace, "DX", "D");
    replay.frames(Vec::new());
    let first = text(&replay);

    // Typed in the Text tab: a word is one step, and the keyboard is still
    // in the text.
    replay.click("Text of DX", Role::MultilineTextInput);
    replay.key(Key::End, Modifiers::COMMAND);
    for letter in ["\n", "*", "a", "b"] {
        replay.type_text(letter);
    }
    let typed = text(&replay);
    assert_eq!(typed, format!("{first}\n*ab"));
    replay.key(Key::Z, Modifiers::COMMAND);
    let undone = text(&replay);
    assert!(
        undone.len() < typed.len() - 1,
        "a word goes at once: {undone:?}"
    );
    replay.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
    assert_eq!(text(&replay), typed);

    // From the other tabs the same history, by key and by menu.
    for tab in ["Parameters"] {
        replay.click(tab, Role::Tab);
        replay.key(Key::Z, Modifiers::COMMAND);
        assert_eq!(text(&replay), undone, "Ctrl+Z on {tab}");
        replay.choose_command("Redo");
        assert_eq!(text(&replay), typed, "Edit > Redo on {tab}");
        replay.choose_command("Undo");
        assert_eq!(text(&replay), undone, "Edit > Undo on {tab}");
        replay.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
        assert_eq!(text(&replay), typed, "Ctrl+Shift+Z on {tab}");
    }
}
