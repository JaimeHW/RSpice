//! The project Library page through the whole application: its intents
//! carried out as the page carries them out, routing to the workspace that
//! edits a view, and opening the transactions they name.

use egui::{Rect, vec2};

use crate::workbench::RSpiceApp;
use crate::workbench::features;
use rspice_app_project::workbench::project::workspace_state::ProjectPage;
use rspice_app_project::workbench::surfaces::project::library::{
    AUDIT_REPORT_ID, LibraryIntent, apply_library_intent,
};
use rspice_app_state::state::{Cell, CellViewRef, Library, View, ViewType};
use rspice_app_state::workbench::workspace::Workspace;

/// Carry `intent` out as the page does, then answer what it raised, as
/// the shell does once the page returns.
fn apply_and_answer(ctx: &egui::Context, app: &mut RSpiceApp, intent: LibraryIntent) {
    apply_library_intent(ctx, &mut features::cx(app), intent);
    app.after_contribution();
}

/// Every kind of view the Library page lists opens the view that was asked
/// for: a real view of each kind, in a cell of its own, is the view in front
/// afterwards. Source and document views are cell views and open in Design,
/// which edits a Verilog-A module and states what the others are bound to; a
/// configuration opens on the Project workspace's Configuration page.
#[test]
fn every_kind_of_view_opens_the_view_that_was_asked_for() {
    for (view_type, name) in [
        (ViewType::Spice, "spice"),
        (ViewType::Verilog, "verilog"),
        (ViewType::VerilogA, "veriloga"),
        (ViewType::VerilogAms, "vams"),
        (ViewType::Document, "document"),
        (ViewType::Extracted, "extracted"),
        (ViewType::Abstract, "abstract"),
        (ViewType::Custom, "custom"),
        (ViewType::Config, "config"),
    ] {
        let mut app = RSpiceApp::test_instance();
        let mut cell = Cell::new("block");
        cell.add_view(View::new(name, view_type));
        let mut library = Library::new("kinds");
        library.add_cell(cell);
        app.state.model.library_manager.add_library(library);
        app.state.workbench.activate(Workspace::Models);
        let reference = CellViewRef::new("kinds", "block", name);
        assert_ne!(app.state.model.workspace.content.active_view, reference);

        apply_and_answer(
            &egui::Context::default(),
            &mut app,
            LibraryIntent::OpenView(reference.clone(), view_type),
        );
        let content = &app.state.model.workspace.content;
        assert_eq!(content.active_view, reference, "{view_type:?}");
        assert_eq!(content.active_view_type(), Some(view_type), "{view_type:?}");
        if view_type == ViewType::Config {
            assert_eq!(app.state.workbench.workspace, Workspace::Project);
            assert_eq!(app.state.project.project_page, ProjectPage::Configuration);
        } else {
            assert_eq!(
                app.state.workbench.workspace,
                Workspace::Design,
                "{view_type:?} opens as a Design document"
            );
        }
    }
}

/// A cell with a symbol view offers Symbol & form in its row's menu; the
/// entry selects that symbol and opens the manager on the page that edits
/// it.
#[test]
fn the_cells_menu_opens_its_symbol_in_symbol_and_form() {
    use rspice_app_project::workbench::project::workspace_state::LibraryCellviewPage;

    let mut app = RSpiceApp::test_instance();
    let mut cell = Cell::new("filter");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    cell.add_view(View::new("symbol", ViewType::Symbol));
    let mut library = Library::new("forms");
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    app.state
        .model
        .library_manager
        .select_view("forms", "filter", "schematic");
    app.state.project.project_page = ProjectPage::Library;
    app.state.workbench.activate(Workspace::Project);
    let mut replay = super::super::replay::Replay::of(app);
    replay.frames(Vec::new());
    replay.key(egui::Key::F10, egui::Modifiers::SHIFT);
    press_named(&mut replay, "Open in Symbol & form");

    let state = &replay.app.state;
    assert_eq!(
        state.project.library_cellview_page,
        LibraryCellviewPage::SymbolForm
    );
    assert_eq!(
        state.model.library_manager.selected_view.as_deref(),
        Some("symbol"),
        "the symbol is the one Symbol & form shows"
    );
    assert_eq!(
        state.workbench.current_route().surface_id(),
        rspice_app_workbench::workbench::routing::surface_catalog::SurfaceId::LibraryCellviewManager
    );
}

/// The page bar holds New library… and, under More, Embed library from
/// folder… and Audit history…, which act on no row.
#[test]
fn the_bar_holds_new_library_and_more_holds_embed_and_audit_history() {
    let mut app = RSpiceApp::test_instance();
    app.state.project.project_page = ProjectPage::Library;
    app.state.workbench.activate(Workspace::Project);
    let mut replay = super::super::replay::Replay::of(app);
    let bar = replay.frames(Vec::new());
    assert!(
        bar.iter()
            .any(|control| control.label == "New library\u{2026}"),
        "New library\u{2026} is on the bar"
    );
    let menu = press_named(&mut replay, "More library actions");
    for entry in ["Embed library from folder\u{2026}", "Audit history\u{2026}"] {
        assert!(
            menu.iter().any(|control| control.label == entry),
            "{entry} is under More"
        );
    }
}

/// The control named `label`, whatever its role, pressed and released at
/// its centre; what the frames after it published.
fn press_named(
    replay: &mut super::super::replay::Replay,
    label: &str,
) -> Vec<super::super::replay::Control> {
    let controls = replay.frames(Vec::new());
    let at = controls
        .iter()
        .find(|control| control.label == label)
        .unwrap_or_else(|| {
            panic!(
                "no control named {label:?}; the controls are {:?}",
                controls
                    .iter()
                    .map(|control| &control.label)
                    .collect::<Vec<_>>()
            )
        })
        .center;
    let press = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    replay.frames(vec![egui::Event::PointerMoved(at), press(true)]);
    replay.frames(vec![press(false)])
}

#[test]
fn cell_action_intents_open_exact_validated_transactions() {
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("intent_test");
    let mut cell = Cell::new("filter");
    cell.add_view(View::new("symbol", ViewType::Symbol));
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    let ctx = egui::Context::default();

    apply_and_answer(
        &ctx,
        &mut app,
        LibraryIntent::NewView {
            library: "intent_test".to_owned(),
            cell: "filter".to_owned(),
        },
    );
    assert!(app.state.project.new_view_dialog);
    assert_eq!(app.state.project.new_view_library, "intent_test");
    assert_eq!(app.state.project.new_view_cell, "filter");

    apply_and_answer(
        &ctx,
        &mut app,
        LibraryIntent::CopyCell {
            library: "intent_test".to_owned(),
            cell: "filter".to_owned(),
        },
    );
    assert!(app.state.project.copy_cell_dialog);
    assert_eq!(app.state.project.copy_cell_source_library, "intent_test");
    assert_eq!(app.state.project.copy_cell_source_cell, "filter");

    apply_and_answer(
        &ctx,
        &mut app,
        LibraryIntent::RenameCell {
            library: "intent_test".to_owned(),
            cell: "filter".to_owned(),
        },
    );
    assert!(app.state.project.rename_cell_dialog);
    assert_eq!(app.state.project.rename_cell_library, "intent_test");
    assert_eq!(app.state.project.rename_cell_current, "filter");

    apply_and_answer(
        &ctx,
        &mut app,
        LibraryIntent::DeleteView(CellViewRef::new("intent_test", "filter", "symbol")),
    );
    assert_eq!(
        app.state
            .project
            .library_deletion_review
            .target
            .as_ref()
            .map(|target| target.display_path()),
        Some("intent_test/filter/symbol".to_owned())
    );
    app.state.project.library_deletion_review.close();

    apply_and_answer(
        &ctx,
        &mut app,
        LibraryIntent::DeleteCell {
            library: "intent_test".to_owned(),
            cell: "filter".to_owned(),
        },
    );
    assert_eq!(
        app.state
            .project
            .library_deletion_review
            .target
            .as_ref()
            .map(|target| target.display_path()),
        Some("intent_test/filter".to_owned())
    );

    apply_and_answer(
        &ctx,
        &mut app,
        LibraryIntent::RenameView(CellViewRef::new("intent_test", "filter", "symbol")),
    );
    assert!(app.state.project.rename_view_dialog);
    assert_eq!(app.state.project.rename_view_library, "intent_test");
    assert_eq!(app.state.project.rename_view_cell, "filter");
    assert_eq!(app.state.project.rename_view_current, "symbol");

    apply_and_answer(&ctx, &mut app, LibraryIntent::NewLibrary);
    assert!(app.state.project.new_library_dialog);

    apply_and_answer(
        &ctx,
        &mut app,
        LibraryIntent::RenameLibrary("intent_test".to_owned()),
    );
    assert!(app.state.project.rename_library_dialog);
    assert_eq!(app.state.project.rename_library_current, "intent_test");

    apply_and_answer(
        &ctx,
        &mut app,
        LibraryIntent::DeleteLibrary("intent_test".to_owned()),
    );
    assert!(app.state.project.delete_library_dialog);
    assert_eq!(app.state.project.delete_library_target, "intent_test");
}

#[test]
fn stale_cell_action_intents_leave_all_transaction_dialogs_closed() {
    let mut app = RSpiceApp::test_instance();
    let ctx = egui::Context::default();

    for intent in [
        LibraryIntent::NewView {
            library: "missing".to_owned(),
            cell: "filter".to_owned(),
        },
        LibraryIntent::CopyCell {
            library: "missing".to_owned(),
            cell: "filter".to_owned(),
        },
        LibraryIntent::RenameCell {
            library: "missing".to_owned(),
            cell: "filter".to_owned(),
        },
        LibraryIntent::DeleteCell {
            library: "missing".to_owned(),
            cell: "filter".to_owned(),
        },
        LibraryIntent::DeleteView(CellViewRef::new("missing", "filter", "symbol")),
        LibraryIntent::RenameView(CellViewRef::new("missing", "filter", "symbol")),
        LibraryIntent::RenameLibrary("missing".to_owned()),
        LibraryIntent::DeleteLibrary("missing".to_owned()),
    ] {
        apply_and_answer(&ctx, &mut app, intent);
    }

    assert!(!app.state.project.new_view_dialog);
    assert!(!app.state.project.copy_cell_dialog);
    assert!(!app.state.project.rename_cell_dialog);
    assert!(!app.state.project.rename_view_dialog);
    assert!(!app.state.project.rename_library_dialog);
    assert!(!app.state.project.delete_library_dialog);
    assert!(app.state.project.library_deletion_review.target.is_none());
}

#[test]
fn audit_history_intent_opens_the_project_library_receipt_view() {
    let mut app = RSpiceApp::test_instance();
    let ctx = egui::Context::default();

    apply_and_answer(&ctx, &mut app, LibraryIntent::ShowAuditHistory);

    assert!(ctx.data(|data| {
        data.get_temp::<bool>(egui::Id::new(AUDIT_REPORT_ID))
            .unwrap_or(false)
    }));
}

/// In the library browser a click on a view selects it, and a double click
/// opens it where it is edited: a symbol view in the symbol editor, in
/// Design, as a library manager opens a cell view.
#[test]
fn a_double_click_on_a_symbol_view_opens_it_in_the_symbol_editor() {
    use egui::accesskit::Role;

    use super::super::replay::Replay;

    let mut app = RSpiceApp::test_instance();
    let mut view = View::new("symbol", ViewType::Symbol);
    rspice_design::symbol::generated::store_generated_symbol(
        &mut view,
        &[rspice_app_state::state::PortSpec {
            name: "a".to_owned(),
            direction: rspice_app_state::state::PortDirection::InOut,
        }],
        |_| None,
    )
    .expect("the symbol stores");
    let mut cell = Cell::new("amp");
    cell.add_view(view);
    let mut library = Library::new("authoring");
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    app.state
        .model
        .library_manager
        .select_cell("authoring", "amp");
    app.state.project.project_page = ProjectPage::Library;
    app.state.workbench.activate(Workspace::Project);
    let mut replay = Replay::of(app);
    replay.frames(Vec::new());

    replay.click("symbol, modified", Role::ListBoxOption);
    let state = &replay.app.state;
    assert_eq!(
        state.workbench.workspace,
        Workspace::Project,
        "a click opens nothing"
    );
    assert_eq!(
        state.model.library_manager.selected_view.as_deref(),
        Some("symbol"),
        "a click selects the view"
    );

    let at = super::super::replay::only(
        &replay.frames(Vec::new()),
        "symbol, modified",
        Role::ListBoxOption,
    )
    .center;
    let press = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    replay.frame(vec![egui::Event::PointerMoved(at), press(true)]);
    replay.frame(vec![press(false)]);
    replay.frame(vec![press(true)]);
    replay.frame(vec![press(false)]);
    replay.frames(Vec::new());
    let state = &replay.app.state;
    assert_eq!(state.workbench.workspace, Workspace::Design);
    assert_eq!(
        state.model.workspace.content.active_view,
        CellViewRef::new("authoring", "amp", "symbol"),
        "the double click opens the symbol"
    );
    assert!(
        state.model.load_active_symbol_document().is_ok(),
        "the symbol editor has it in front"
    );
}

/// A library clicked in the page's Library column is the one the page
/// shows, even when the built-in library is open.
#[test]
fn a_library_clicked_in_the_column_leaves_the_built_in_library() {
    use egui::accesskit::Role;

    use super::super::replay::{Replay, only};
    use rspice_app_state::veriloga_library::BUILTIN_VERILOGA_LIBRARY;

    let mut app = RSpiceApp::test_instance();
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    let mut library = Library::new("authoring");
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    app.state.project.project_page = ProjectPage::Library;
    app.state.workbench.activate(Workspace::Project);
    let mut replay = Replay::of(app);
    replay.frames(Vec::new());
    let ctx = replay.ctx().clone();
    apply_library_intent(
        &ctx,
        &mut features::cx(&mut replay.app),
        LibraryIntent::BuiltinModels(
            rspice_app_project::workbench::surfaces::project::library::builtin_models::BuiltinModelsIntent::ShowLibrary,
        ),
    );

    let controls = replay.frames(Vec::new());
    // The column announces a row's access after its name.
    only(
        &controls,
        &format!("{BUILTIN_VERILOGA_LIBRARY}, Read-only"),
        Role::ListBoxOption,
    );
    let row = only(&controls, "authoring", Role::ListBoxOption).center;
    let press = |pressed| egui::Event::PointerButton {
        pos: row,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    replay.frames(vec![egui::Event::PointerMoved(row), press(true)]);
    replay.frames(vec![press(false)]);

    let state = &replay.app.state;
    assert!(
        !state.project.builtin_models.open,
        "the page leaves the built-in library"
    );
    assert_eq!(
        state.model.library_manager.selected_library.as_deref(),
        Some("authoring")
    );
}

/// Every string one whole application frame painted, one per line.
fn painted_frame(app: &mut RSpiceApp) -> String {
    fn collect(shape: &egui::epaint::Shape, text: &mut String) {
        match shape {
            egui::epaint::Shape::Text(shape) => {
                text.push_str(shape.galley.text());
                text.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, text);
                }
            }
            _ => {}
        }
    }
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut output = None;
    for _ in 0..3 {
        output = Some(ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 900.0))),
                ..Default::default()
            },
            |ui| {
                let ctx = ui.ctx().clone();
                app.prepare_frame(&ctx);
                app.render_frame_chrome(ui);
                app.render_frame_dialogs(&ctx);
            },
        ));
    }
    let mut text = String::new();
    for clipped in &output.expect("three frames ran").shapes {
        collect(&clipped.shape, &mut text);
    }
    text
}

/// A library page over `work`, whose cells `amp` (with a schematic) and
/// `bias` (with none) are in a writable library beside the read-only `ref`,
/// with `amp` selected.
fn filtered_library_app() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let mut amp = Cell::new("amp");
    let mut schematic = View::new("schematic", ViewType::Schematic);
    schematic.modified = true;
    amp.add_view(schematic);
    amp.add_view(View::new("symbol", ViewType::Symbol));
    let mut work = Library::new("work");
    work.add_cell(amp);
    work.add_cell(Cell::new("bias"));
    app.state.model.library_manager.add_library(work);
    let mut reference = Library::new("ref");
    reference.read_only = true;
    app.state.model.library_manager.add_library(reference);
    app.state
        .model
        .library_manager
        .select_view("work", "amp", "schematic");
    app.state.workbench.activate(Workspace::Project);
    app.state.project.project_page = ProjectPage::Library;
    app
}

/// The rows state only the exception: a read-only library carries a lock,
/// read out with its name, and a modified view is marked; a writable library
/// and a saved view say nothing, and no column spells the access out.
#[test]
fn library_rows_mark_only_a_read_only_library_and_a_modified_view() {
    let mut app = filtered_library_app();
    let text = painted_frame(&mut app);
    let lines = text.lines().collect::<Vec<_>>();
    for retired in [
        "RW",
        "RO",
        "saved",
        "writable",
        "working changes",
        "Read-only",
    ] {
        assert!(!lines.contains(&retired), "{retired:?} in:\n{text}");
    }
    assert!(lines.contains(&"modified"), "{text}");

    let mut replay = super::super::replay::Replay::of(filtered_library_app());
    let rows = replay.frames(Vec::new());
    let labels = rows
        .iter()
        .map(|control| control.label.as_str())
        .collect::<Vec<_>>();
    assert!(labels.contains(&"ref, Read-only"), "{labels:?}");
    assert!(labels.contains(&"work"), "{labels:?}");
}

/// A filter that hides the selected cell empties the View column; the Cell
/// column counts "1 of 2" and says when nothing matches. A new project
/// starts with no filter.
#[test]
fn a_filter_states_what_it_hides_and_never_acts_on_a_hidden_cell() {
    let mut app = filtered_library_app();
    app.state.project.project_library_filter = "bias".to_owned();
    let hidden = painted_frame(&mut app);
    let lines = hidden.lines().collect::<Vec<_>>();
    assert!(lines.contains(&"1 of 2"), "{hidden}");
    assert!(lines.contains(&"No cell selected"), "{hidden}");

    app.state.project.project_library_filter = "zzz".to_owned();
    let none = painted_frame(&mut app);
    assert!(
        none.contains("No cells match \u{201c}zzz\u{201d}"),
        "{none}"
    );

    app.state.project.on_project_changed();
    assert!(app.state.project.project_library_filter.is_empty());
}

/// The Library page is the Library Manager, under Virtuoso's name for it:
/// "Library Manager" chosen in the palette from another workspace opens the
/// Project workspace on the Library page, and the Models page is found under
/// its own name, not under the manager's.
#[test]
fn the_palettes_library_manager_opens_the_library_page() {
    let mut app = RSpiceApp::test_instance();
    app.state.project.project_page = ProjectPage::Overview;
    app.state.workbench.activate(Workspace::Models);
    let mut replay = super::super::replay::Replay::of(app);
    replay.frames(Vec::new());

    replay.choose_command("Library Manager");
    replay.frames(Vec::new());
    assert_eq!(replay.app.state.workbench.workspace, Workspace::Project);
    assert_eq!(replay.app.state.project.project_page, ProjectPage::Library);

    replay.choose_command_under("Models", "Tools");
    replay.frames(Vec::new());
    assert_eq!(replay.app.state.workbench.workspace, Workspace::Models);
}
