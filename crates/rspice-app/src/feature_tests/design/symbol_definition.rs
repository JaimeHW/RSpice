//! Importing a symbol through the whole application: the import opens a
//! project session and reads the platform's file access.

use crate::workbench::app_state::AppState;
use rspice_app_design::workbench::app::dialogs::symbol_definition::open_symbol_import_dialog;
use rspice_app_state::state::CellViewRef;

#[test]
fn import_action_opens_an_isolated_draft_in_the_writable_project_library() {
    let mut state = AppState::default();
    state.open_project_session();

    open_symbol_import_dialog(
        &mut state.design.symbol_import,
        &state.model,
        &mut state.workbench,
        &state.platform,
    );

    assert!(state.design.symbol_import.open);
    assert_eq!(
        state.design.symbol_import.target_library,
        state.model.workspace.content.active_view.library
    );
    assert!(state.design.symbol_import.source_text.is_empty());
    assert!(!state.design.symbol_import.dirty);
}

/// Importing a symbol opens what it made in the symbol editor, as Create
/// symbol does: the dialog's primary button publishes it and the symbol is
/// the view in front of the Design workspace.
#[test]
fn importing_a_symbol_opens_it_in_the_symbol_editor() {
    use crate::feature_tests::replay::Replay;
    use egui::accesskit::Role;
    use rspice_app_design::workbench::app::dialogs::symbol_definition::state::SymbolImportBindingChoice;
    use rspice_app_state::workbench::workspace::Workspace;

    let mut replay = Replay::new();
    let state = &mut replay.app.state;
    open_symbol_import_dialog(
        &mut state.design.symbol_import,
        &state.model,
        &mut state.workbench,
        &state.platform,
    );
    let library = state.design.symbol_import.target_library.clone();
    state.design.symbol_import.accept_source(
        "review.svg".to_owned(),
        r#"<svg><rect x="0" y="0" width="40" height="20"/></svg>"#.to_owned(),
    );
    state.design.symbol_import.binding_choice = SymbolImportBindingChoice::UnboundForReview;
    replay.click("Import into project library", Role::Button);

    let state = &replay.app.state;
    assert!(!state.design.symbol_import.open, "the import finished");
    assert_eq!(
        state.model.workspace.content.active_view,
        CellViewRef::new(&library, "review", "symbol"),
        "the imported symbol is in front"
    );
    assert_eq!(state.workbench.workspace, Workspace::Design);
}
