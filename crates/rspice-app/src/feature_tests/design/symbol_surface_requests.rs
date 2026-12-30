//! The symbol surface's requests answered through the whole application: each one
//! rechecks the open view and the project's write authority before it acts.

use crate::feature_tests::replay::Replay;
use crate::workbench::{AppState, RSpiceApp};
use egui::accesskit::Role;
use rspice_app_design::schematic::symbol_editor::*;
use rspice_app_state::state::{Cell, CellViewRef, Library, View, ViewType};
use rspice_app_state::workbench::app_state::model::LibraryReference;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_design::library::folder::LibraryPath;
use rspice_schematic_editor::symbol_editor::surface::SymbolSurfaceAction;
use rspice_schematic_editor::symbol_editor::surface::SymbolSurfaceRequest;

#[test]
fn symbol_surface_requests_recheck_the_view_and_write_authority() {
    let action = SymbolSurfaceAction::GenerateFromSchematic;
    for stale_view in [true, false] {
        let mut state = AppState::default();
        let mut library = Library::new("work");
        let mut cell = Cell::new("amp");
        cell.add_view(View::new("schematic", ViewType::Schematic));
        cell.add_view(View::new("symbol", ViewType::Symbol));
        library.add_cell(cell);
        state.model.library_manager.add_library(library);
        state.open_workspace_view(CellViewRef::new("work", "amp", "symbol"));
        let before = state.model.load_active_symbol_document().unwrap();
        let request = SymbolSurfaceRequest {
                source: rspice_app_design::workbench::app::actions::workspace::symbol_document::symbol_editor_request_source(
                    &state.model,
                    &state.workbench,
                ),
                action,
            };
        if stale_view {
            state.open_workspace_view(CellViewRef::new("work", "amp", "schematic"));
            state.open_workspace_view(CellViewRef::new("work", "amp", "symbol"));
        } else {
            state
                .model
                .workspace
                .content
                .set_active_read_only_reference(true);
        }
        assert!(
            !apply_surface_request(&mut state.canvas_frame(), request),
            "{action:?}, stale view: {stale_view}"
        );
        assert!(!state.project.copy_cell_dialog);
        assert_eq!(state.model.load_active_symbol_document().unwrap(), before);
        assert!(!state.can_undo_active_symbol_document());
    }
}

/// A symbol of a read-only library shows the one read-only banner every
/// document shows, not one of its own beside it, and the banner's button
/// opens the copy into a project library.
#[test]
fn a_read_only_library_symbol_has_one_banner_that_copies_the_cell() {
    let mut replay = Replay::of(RSpiceApp::test_instance());
    let state = &mut replay.app.state;
    let mut library = Library::new("vendor");
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("symbol", ViewType::Symbol));
    library.add_cell(cell);
    library.read_only = true;
    state.model.library_manager.add_library(library);
    state.open_workspace_view(CellViewRef::new("vendor", "amp", "symbol"));
    state.workbench.activate(Workspace::Design);
    assert!(state.model.active_view_read_only());

    // One banner, so one button: `click` finds exactly one.
    replay.click("Copy to project library\u{2026}", Role::Button);

    let project = &replay.app.state.project;
    assert!(project.copy_cell_dialog);
    assert_eq!(project.copy_cell_source_library, "vendor");
    assert_eq!(project.copy_cell_source_cell, "amp");
}

/// The banner's copy goes to the project's own library, not to a shared one
/// that could be written too, and the copy is what is in front afterwards.
#[test]
fn a_copy_from_a_read_only_view_goes_to_the_projects_library_and_opens() {
    let mut replay = Replay::of(RSpiceApp::test_instance());
    let state = &mut replay.app.state;
    let own = state.model.workspace.content.project.root_library.clone();
    let mut vendor = Library::new("vendor");
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("symbol", ViewType::Symbol));
    vendor.add_cell(cell);
    vendor.read_only = true;
    let libraries = &mut state.model.library_manager;
    libraries.add_library(vendor);
    libraries.add_library(Library::new("a_shared_one"));
    libraries.insert_reference(LibraryReference::new(
        "a_shared_one",
        LibraryPath::new("shared/a_shared_one").expect("a path"),
        uuid::Uuid::new_v4(),
    ));
    state.open_workspace_view(CellViewRef::new("vendor", "amp", "symbol"));
    state.workbench.activate(Workspace::Design);

    replay.click("Copy to project library\u{2026}", Role::Button);
    let project = &replay.app.state.project;
    assert_eq!(project.copy_cell_target_library, own);
    let copy = project.copy_cell_name.clone();
    replay.click("Copy", Role::Button);

    let model = &replay.app.state.model;
    assert_eq!(
        model.workspace.content.active_view,
        CellViewRef::new(&own, &copy, "symbol")
    );
    assert!(!model.active_view_read_only(), "the copy can be edited");
}
