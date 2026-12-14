//! Every Verilog-A source is a cell view: File > Import makes cell views of
//! its own, a module lands in the cell named after it, and a deck's reference
//! to a module opens that module's tab.

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{
    DESKTOP, add_veriloga_cell, frame, open_in_design, open_project_app, themed_context,
};
use rspice_app_code::workbench::documents::source_editing;
use rspice_app_state::state::{
    Cell, CellViewRef, Library, PortDirection, PortSpec, ProjectSourceOwner, SymbolDocument, View,
    ViewType,
};
use rspice_app_state::workbench::workspace::Workspace;

/// A module lands in the cell named after it, unless that name is taken by a
/// cell that already has a Verilog-A view or declares a different interface;
/// then the first free `<module>_va`, `<module>_va2`, ... A cell of that name
/// that declares the module's interface and has no Verilog-A view takes it.
#[test]
fn a_module_takes_its_own_cell_name_or_the_first_free_suffixed_one() {
    let mut libraries = rspice_app_state::state::LibraryManager::default();
    let mut library = Library::new("work");
    let mut amp = Cell::new("amp");
    amp.add_view(View::new("veriloga", ViewType::VerilogA));
    library.add_cell(amp);
    library.add_cell(Cell::new("amp_va"));
    for (name, pins) in [("buf", ["in", "out"]), ("inv", ["a", "y"])] {
        let mut cell = Cell::new(name);
        let mut symbol = View::new("symbol", ViewType::Symbol);
        SymbolDocument::generated_from_ports(
            &pins
                .iter()
                .map(|pin| PortSpec {
                    name: (*pin).to_owned(),
                    direction: PortDirection::InOut,
                })
                .collect::<Vec<_>>(),
        )
        .store_in_view(&mut symbol)
        .unwrap();
        cell.add_view(symbol);
        library.add_cell(cell);
    }
    libraries.add_library(library);
    let no_schematics = |_: &CellViewRef| None;
    let interface_of = |cell: &Cell, reference: &CellViewRef| {
        rspice_app_state::state::workspace::declared_cell_interface(
            &no_schematics,
            cell,
            &reference.library,
        )
    };
    let module =
        |name: &str, ports: [&str; 2]| rspice_app_state::state::workspace::DeclaredModule {
            name: name.to_owned(),
            ports: ports.iter().map(|port| (*port).to_owned()).collect(),
        };
    let place = |name: &str, ports: [&str; 2], reserved: &[String]| {
        rspice_app_state::state::workspace::hdl_cell_for_module(
            &libraries,
            &interface_of,
            "work",
            &module(name, ports),
            reserved,
            ViewType::VerilogA,
        )
    };

    assert_eq!(
        place("fresh", ["p", "n"], &[]),
        (CellViewRef::new("work", "fresh", "veriloga"), true)
    );
    assert_eq!(
        place("amp", ["p", "n"], &[]),
        (CellViewRef::new("work", "amp_va2", "veriloga"), true),
        "amp has a Verilog-A view and amp_va is taken"
    );
    assert_eq!(
        place("buf", ["in", "out"], &[]),
        (CellViewRef::new("work", "buf", "veriloga"), false),
        "buf declares the module's interface and has no Verilog-A view"
    );
    assert_eq!(
        place("inv", ["in", "out"], &[]),
        (CellViewRef::new("work", "inv_va", "veriloga"), true),
        "inv declares a different interface"
    );
    assert_eq!(
        place("fresh", ["p", "n"], &["fresh".to_owned()]),
        (CellViewRef::new("work", "fresh_va", "veriloga"), true),
        "a name the same transaction claimed is taken"
    );
    assert_eq!(
        place("AMP", ["p", "n"], &[]),
        (CellViewRef::new("work", "AMP_va2", "veriloga"), true),
        "a name taken in another case is taken"
    );
    assert_eq!(
        place("étage", ["p", "n"], &["ÉTAGE".to_owned()]),
        (CellViewRef::new("work", "étage_va", "veriloga"), true),
        "a name claimed in another Unicode case is taken"
    );
}

/// The same rule over Unicode: a cell that differs from the module's name
/// only by case or composition is that name, so File > Import never creates
/// a cell beside one it aliases.
#[test]
fn a_module_never_lands_beside_a_cell_its_name_aliases() {
    let mut libraries = rspice_app_state::state::LibraryManager::default();
    let mut library = Library::new("work");
    let mut upper = Cell::new("ÉTAGE");
    upper.add_view(View::new("veriloga", ViewType::VerilogA));
    library.add_cell(upper);
    // "é" spelled as "e" and a combining acute accent.
    let mut decomposed = Cell::new("cafe\u{301}");
    decomposed.add_view(View::new("veriloga", ViewType::VerilogA));
    library.add_cell(decomposed);
    libraries.add_library(library);
    let no_interface = |_: &Cell, _: &CellViewRef| Vec::new();
    let place = |name: &str| {
        rspice_app_state::state::workspace::hdl_cell_for_module(
            &libraries,
            &no_interface,
            "work",
            &rspice_app_state::state::workspace::DeclaredModule {
                name: name.to_owned(),
                ports: Vec::new(),
            },
            &[],
            ViewType::VerilogA,
        )
    };

    assert_eq!(
        place("étage"),
        (CellViewRef::new("work", "étage_va", "veriloga"), true)
    );
    assert_eq!(
        place("caf\u{e9}"),
        (CellViewRef::new("work", "caf\u{e9}_va", "veriloga"), true)
    );
}

/// A project-wide source moves into a cell view under the rule above. Its
/// root's stem names the cell when the source does not parse, so an accented
/// stem whose cell exists in another case lands at the suffixed name rather
/// than failing to move.
const TWO_TOP_MODULES: &str = "`include \"disciplines.vams\"\nmodule child(p, n);\n  inout p, n;\n  electrical p, n;\n  analog I(p, n) <+ V(p, n);\nendmodule\nmodule first(a, b);\n  inout a, b;\n  electrical a, b;\n  child c1(a, b);\nendmodule\nmodule second(x, y);\n  inout x, y;\n  electrical x, y;\n  analog I(x, y) <+ V(x, y) / 1k;\nendmodule\n";

/// With no Verilog-A tab in front, an imported file is read into the form,
/// and committing it makes one cell view per top module, all served by one
/// source, and opens the first in Design. A module the file only
/// instantiates is not a top and gets no cell. An edit made through one
/// module's view is the source the other module's view compiles.
#[test]
fn import_with_no_veriloga_tab_creates_the_cells_and_opens_the_first() {
    let mut app = open_project_app();
    let library = app
        .state
        .model
        .workspace
        .content
        .active_view
        .library
        .clone();
    source_editing::import_dropped_veriloga_sources(
        &app.state.model,
        &mut app.state.code.source_editing.veriloga,
        vec![source_editing::PickedSource {
            name: "pair.va".to_owned(),
            contents: TWO_TOP_MODULES.to_owned(),
            folder: None,
        }],
    )
    .expect("the file is read");
    let form = app
        .state
        .code
        .source_editing
        .veriloga
        .import_form
        .clone()
        .expect("the import form opened");
    assert_eq!(form.library, library, "the active design's library");
    assert_eq!(
        form.closure.modules.as_ref().map(|modules| modules
            .iter()
            .map(|module| module.name.as_str())
            .collect::<Vec<_>>()),
        Ok(vec!["first", "second"])
    );

    let first = app.commit_veriloga_import().expect("the cells are created");

    assert_eq!(first, CellViewRef::new(&library, "first", "veriloga"));
    let second = CellViewRef::new(&library, "second", "veriloga");
    let served = |app: &RSpiceApp, reference: &CellViewRef| {
        let bundle = app
            .state
            .model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(reference.clone()))
            .expect("each module's view is served by the source");
        (bundle.id(), bundle.root().content().to_owned())
    };
    let (shared, text) = served(&app, &first);
    assert_eq!(served(&app, &second), (shared, text.clone()), "one source");
    assert_eq!(text, TWO_TOP_MODULES);
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .project_sources
            .iter_bundles()
            .filter(|bundle| bundle.root().logical_path() == "pair.va")
            .count(),
        1,
        "the file is held once"
    );
    let binds = |app: &RSpiceApp, reference: &CellViewRef| {
        rspice_app_state::state::workspace::project_veriloga_binding_for_view(
            &app.state.model.workspace,
            &app.state.model.library_manager,
            reference,
        )
        .expect("each view binds its module")
        .selected_module()
        .to_owned()
    };
    assert_eq!(binds(&app, &first), "first");
    assert_eq!(binds(&app, &second), "second");

    open_in_design(&mut app.state, &second);
    let selected =
        source_editing::selected_veriloga_source_in(&app.state.model).expect("second's source");
    assert_eq!(selected.view(), &second);
    assert_eq!(selected.selected_module(), Some("second"));
    let edited = TWO_TOP_MODULES.replace("/ 1k", "/ 2k");
    assert!(
        source_editing::replace_selected_veriloga_file(
            &mut app.source_editing_parts(),
            &selected,
            "pair.va",
            edited.clone()
        )
        .expect("the edit applies")
    );
    assert_eq!(
        served(&app, &first),
        (shared, edited),
        "first sees the edit"
    );
    assert_eq!(binds(&app, &first), "first", "and still selects its module");
    open_in_design(&mut app.state, &first);
    assert!(
        app.state
            .model
            .library_manager
            .get_library(&library)
            .and_then(|library| library.get_cell("child"))
            .is_none(),
        "an instantiated module is not a top"
    );
    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    assert_eq!(app.state.model.workspace.content.active_view, first);
    assert!(app.state.code.source_editing.veriloga.import_form.is_none());
}

/// A file the front end cannot read is refused in the form, and committing
/// it anyway creates nothing.
#[test]
fn import_of_an_unparseable_file_creates_nothing() {
    let mut app = open_project_app();
    let sources = app.state.model.workspace.content.project_sources.clone();
    let cells = app
        .state
        .model
        .library_manager
        .libraries_by_key()
        .map(|(_, library)| library.cell_count())
        .sum::<usize>();
    source_editing::import_dropped_veriloga_sources(
        &app.state.model,
        &mut app.state.code.source_editing.veriloga,
        vec![source_editing::PickedSource {
            name: "broken.va".to_owned(),
            contents: "module broken(p, n;\nendmodule\n".to_owned(),
            folder: None,
        }],
    )
    .expect("the file is read");
    let form = app
        .state
        .code
        .source_editing
        .veriloga
        .import_form
        .clone()
        .expect("the form opens to say why");
    assert!(form.closure.modules.is_err());

    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    let output = frame(&ctx, &mut app, DESKTOP);
    let refusal = output
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|update| {
            update.nodes.iter().any(|(_, node)| {
                node.value()
                    .is_some_and(|value| value.starts_with("broken.va cannot be read"))
            })
        });
    assert!(refusal, "the status line states the refusal");

    assert!(app.commit_veriloga_import().is_err());
    assert_eq!(app.state.model.workspace.content.project_sources, sources);
    assert_eq!(
        app.state
            .model
            .library_manager
            .libraries_by_key()
            .map(|(_, library)| library.cell_count())
            .sum::<usize>(),
        cells
    );
}

/// The text of the root file `reference`'s bundle holds.
fn root_text(app: &RSpiceApp, reference: &CellViewRef) -> String {
    app.state
        .model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&ProjectSourceOwner::cell_view(reference.clone()))
        .expect("the view owns a bundle")
        .root()
        .content()
        .to_owned()
}

/// File > Import with a Verilog-A tab in front makes cell views of its own,
/// exactly as with none: the form opens, and the module being edited keeps
/// every byte, before the commit and after it.
#[test]
fn import_with_a_veriloga_tab_in_front_opens_the_form_and_leaves_the_view_alone() {
    use rspice_app_code::workbench::code::commands::SourceCommand;

    let mut app = open_project_app();
    let (reference, _) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    let sources = app.state.model.workspace.content.project_sources.clone();
    let text = root_text(&app, &reference);

    app.execute_command_key(SourceCommand::ImportVerilogA.key());
    assert!(app.state.code.source_editing.veriloga.import_requested);
    source_editing::complete_veriloga_file_pick(
        &mut app.source_editing_parts(),
        "pair.va",
        TWO_TOP_MODULES,
    );

    let form = app
        .state
        .code
        .source_editing
        .veriloga
        .import_form
        .clone()
        .expect("the import form opened");
    assert_eq!(form.file_name, "pair.va");
    assert!(
        app.state
            .code
            .source_editing
            .veriloga
            .replace_review
            .is_none()
    );
    assert_eq!(
        app.state.model.workspace.content.project_sources, sources,
        "nothing changes until the form commits"
    );
    assert_eq!(root_text(&app, &reference), text);

    app.commit_veriloga_import().expect("the cells are created");
    assert_eq!(
        root_text(&app, &reference),
        text,
        "the view that was in front is not the import's"
    );
}

/// A file dropped onto the Design Verilog-A editor goes to the import form;
/// it never replaces the source under the pointer.
#[test]
fn a_file_dropped_on_the_veriloga_editor_opens_the_import_form() {
    let mut app = open_project_app();
    let (reference, _) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    let sources = app.state.model.workspace.content.project_sources.clone();
    let text = root_text(&app, &reference);

    let _ = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DESKTOP)),
            dropped_files: vec![egui::DroppedFile {
                name: "pair.va".to_owned(),
                bytes: Some(TWO_TOP_MODULES.as_bytes().into()),
                ..Default::default()
            }],
            ..Default::default()
        },
        |ui| {
            app.prepare_frame(ui.ctx());
            app.render_frame_chrome(ui);
            app.render_frame_dialogs(ui.ctx());
        },
    );

    assert_eq!(
        app.state
            .code
            .source_editing
            .veriloga
            .import_form
            .as_ref()
            .map(|form| form.file_name.as_str()),
        Some("pair.va"),
        "the drop opened the import form"
    );
    assert_eq!(app.state.model.workspace.content.project_sources, sources);
    assert_eq!(root_text(&app, &reference), text);
}

/// A Verilog-A source dropped anywhere in an open project goes to the import
/// form: on the Netlist page it is never opened as a deck, and on a page with
/// no Verilog-A view in front it is not ignored.
#[test]
fn a_veriloga_source_dropped_on_any_page_opens_the_import_form_and_never_a_deck() {
    for workspace in [
        rspice_app_state::workbench::workspace::Workspace::Netlist,
        rspice_app_state::workbench::workspace::Workspace::Design,
        rspice_app_state::workbench::workspace::Workspace::Simulate,
    ] {
        let mut app = open_project_app();
        app.state.workbench.activate(workspace);
        let ctx = themed_context();
        frame(&ctx, &mut app, DESKTOP);
        let decks = app.state.model.workspace.content.decks.clone();

        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DESKTOP)),
                dropped_files: vec![egui::DroppedFile {
                    name: "pair.va".to_owned(),
                    bytes: Some(TWO_TOP_MODULES.as_bytes().into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
            |ui| {
                app.prepare_frame(ui.ctx());
                app.render_frame_chrome(ui);
                app.render_frame_dialogs(ui.ctx());
            },
        );
        frame(&ctx, &mut app, DESKTOP);

        assert_eq!(
            app.state
                .code
                .source_editing
                .veriloga
                .import_form
                .as_ref()
                .map(|form| form.file_name.as_str()),
            Some("pair.va"),
            "the drop on {workspace:?} opened the import form"
        );
        assert_eq!(
            app.state.model.workspace.content.decks, decks,
            "the drop on {workspace:?} opened no deck"
        );
        assert!(
            app.state.code.netlist.open_deck.is_none(),
            "no deck is open after the drop on {workspace:?}"
        );
    }
}

const REPLACEMENT: &str = "module gain(p, n);\n  inout p, n;\n  electrical p, n;\n  analog I(p, n) <+ V(p, n) / 2k;\nendmodule\n";

/// Replace from file… for the open `model.va`, as its row's menu on the
/// Files rail asks for it, then the picked file handed straight to the
/// confirmation it opens. No frame runs between the two, so the native
/// picker the request asks for never opens.
fn pick_replacement(app: &mut RSpiceApp) {
    let mut parts = app.source_editing_parts();
    source_editing::request_veriloga_source_replacement(&mut parts, "model.va")
        .expect("model.va can be replaced");
    assert!(
        parts.code.veriloga.import_requested,
        "Replace from file asks for a file"
    );
    source_editing::complete_veriloga_file_pick(&mut parts, "replacement.va", REPLACEMENT);
    assert!(app.state.code.source_editing.veriloga.import_form.is_none());
}

/// The confirmation, settled: a few frames so it has faded in.
fn settled_confirmation(ctx: &egui::Context, app: &mut RSpiceApp) -> egui::FullOutput {
    for _ in 0..12 {
        frame(ctx, app, DESKTOP);
    }
    frame(ctx, app, DESKTOP)
}

/// "Replace source from file…" replaces nothing when the file arrives: the
/// confirmation names the file it replaces, Cancel leaves it byte for byte,
/// and only Replace rewrites it.
#[test]
fn replace_source_from_file_replaces_only_after_its_confirmation() {
    let mut app = open_project_app();
    let (reference, _) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    let original = root_text(&app, &reference);

    pick_replacement(&mut app);
    assert_eq!(
        root_text(&app, &reference),
        original,
        "the pick replaced nothing"
    );
    assert!(
        app.state
            .code
            .source_editing
            .veriloga
            .replace_review
            .is_some(),
        "the confirmation opened"
    );
    let output = settled_confirmation(&ctx, &mut app);
    let names_the_file = output
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|update| {
            update.nodes.iter().any(|(_, node)| {
                node.label() == Some("Replaces") && node.value() == Some("model.va")
            })
        });
    assert!(
        names_the_file,
        "the confirmation names the file it replaces"
    );
    let cancel = node_center(&output, "Cancel").expect("the confirmation offers Cancel");
    click(&ctx, &mut app, cancel);
    assert!(
        app.state
            .code
            .source_editing
            .veriloga
            .replace_review
            .is_none()
    );
    assert_eq!(
        root_text(&app, &reference),
        original,
        "Cancel replaced nothing"
    );

    pick_replacement(&mut app);
    let output = settled_confirmation(&ctx, &mut app);
    let replace = node_center(&output, "Replace").expect("the confirmation offers Replace");
    click(&ctx, &mut app, replace);

    assert!(
        app.state
            .code
            .source_editing
            .veriloga
            .replace_review
            .is_none()
    );
    assert_eq!(root_text(&app, &reference), REPLACEMENT);
}

/// The bounds of the accessible node labelled `label`, in points.
fn node_center(output: &egui::FullOutput, label: &str) -> Option<egui::Pos2> {
    output
        .platform_output
        .accesskit_update
        .as_ref()?
        .nodes
        .iter()
        .find(|(_, node)| node.label() == Some(label))
        .and_then(|(_, node)| node.bounds())
        .map(|bounds| {
            egui::pos2(
                ((bounds.x0 + bounds.x1) * 0.5) as f32,
                ((bounds.y0 + bounds.y1) * 0.5) as f32,
            )
        })
}

fn click(ctx: &egui::Context, app: &mut RSpiceApp, at: egui::Pos2) {
    for pressed in [true, false] {
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DESKTOP)),
                events: vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ui| {
                app.prepare_frame(ui.ctx());
                app.render_frame_chrome(ui);
                app.render_frame_dialogs(ui.ctx());
            },
        );
    }
}

/// A deck whose `.veriloga` card names `reference`'s module by its key.
fn deck_naming(app: &RSpiceApp, reference: &CellViewRef, module: &str) -> String {
    let bundle = app
        .state
        .model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&ProjectSourceOwner::cell_view(reference.clone()))
        .expect("the view owns a bundle");
    let key = rspice_app_state::state::project_sources::project_veriloga_bundle_source_key(
        app.state.model.workspace.content.project.id(),
        bundle,
        module,
    )
    .expect("the module's key");
    format!(
        "owned deck\nV1 p 0 DC 1\nX1 p 0 {module}\n{}\n.op\n.end\n",
        rspice_simulation::netlist_preparation::project_veriloga_directive(&key, module)
    )
}

/// The Netlist workspace's dependency row for a module names its cell view
/// and opens that view's tab in Design. There is no second editor.
#[test]
fn open_in_design_from_a_netlist_dependency_row_opens_the_tab() {
    let mut app = open_project_app();
    let (reference, _) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    app.state
        .seed_test_deck(deck_naming(&app, &reference, "gain"));
    app.state.workbench.activate(Workspace::Netlist);
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    let output = frame(&ctx, &mut app, DESKTOP);
    let row = node_center(&output, "gain \u{00b7} Verilog-A")
        .expect("the dependency row names the module's cell view");

    click(&ctx, &mut app, row);

    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    assert_eq!(app.state.model.workspace.content.active_view, reference);
    assert!(
        app.state
            .model
            .workspace
            .content
            .open_views
            .iter()
            .any(|open| open.reference == reference),
        "the module's tab is open"
    );
}
