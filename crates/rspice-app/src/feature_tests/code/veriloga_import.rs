//! File > Import Verilog-A/AMS reads a root file with every file its
//! includes reach: from the files picked or dropped with it, then from the
//! folder it was read from, then from the folders Locate found missing ones
//! in. A file still missing is a row the reader locates, and the import
//! waits for it rather than refusing. A file read from disk stays a file:
//! copied into the project folder, or used where it is.

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{
    DESKTOP, frame, frame_with, open_project_app, themed_context,
};
use rspice_app_code::workbench::code::commands::SourceCommand;
use rspice_app_code::workbench::documents::source_editing;
use rspice_app_state::state::workspace::ImportedInclude;
use rspice_app_state::state::{CellViewRef, ProjectSourceOwner};

/// A root whose parameter and body live in files of their own, as the model
/// authors' sources keep them.
const ROOT: &str = "`include \"disciplines.vams\"\nmodule gainer(a, b);\n  inout a, b;\n  electrical a, b;\n`include \"params.inc\"\n  analog begin\n`include \"body.inc\"\n  end\nendmodule\n";

const PARAMS: &str = "  parameter real g = 2;\n";

const BODY: &str = "    I(a, b) <+ g * V(a, b);\n";

const SV_PACKAGE: &str = include_str!("../../../../../tests/gui-reference/types.svh");
const SV_DOUBLER: &str = include_str!("../../../../../tests/gui-reference/doubler.sv");

/// Start with the picked files. Use the resulting library pin names and the
/// actual toolbar, schematic, Run and measurement controls for the rest.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn imported_sv_cell_doubles_a_voltage_through_run_and_reopen() {
    use crate::feature_tests::engineer::{Engineer, kept, pin};
    use egui::accesskit::Role;

    let mut e = Engineer::new_project("realnumber");
    let app = &mut e.replay.app;
    app.execute_command_key(SourceCommand::ImportVerilogA.key());
    source_editing::complete_veriloga_files_pick(
        &mut app.source_editing_parts(),
        &[("doubler.sv", SV_DOUBLER), ("types.svh", SV_PACKAGE)],
        None,
    );
    e.press("Create cells", Role::Button);
    super::veriloga_design::wait_for_compile(&themed_context(), &mut e.replay.app);
    e.top_sheet();
    let source = e.place(
        "voltage source",
        "Voltage Source",
        (120, 240),
        &[("Name", "v1"), ("DC voltage, V", "0.25")],
    );
    e.connect(&source, &["vin", "0"]);
    let block = e.place("doubler", "doubler", (400, 240), &[("Name", "x1")]);
    e.label(pin(&block, "x"), "vin");
    e.label(pin(&block, "y"), "out");
    let load = e.place(
        "resistor",
        "Resistor",
        (700, 240),
        &[("Name", "r1"), ("Resistance, Ω", "1k")],
    );
    e.connect(&load, &["out", "0"]);
    e.transient("100p", "10n");
    e.run();
    let output = "avg(V(out), 8n, 9n)";
    let value = e.measure(output);
    assert!((value - 0.5).abs() < 1e-6, "V(out) = {value}");
    assert_eq!(kept(&e.reopened(), output), value);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn systemverilog_doubler_import() {
    use rspice_app_services::workbench::lifecycle::project_lifecycle::{
        DestinationAuthority, SaveScope, save_native,
    };
    use rspice_app_state::state::{PortDirection, ViewType};
    use rspice_design::library::metadata::{PortCarrier, decode_source_view_ports};
    let mut app = open_project_app();
    app.execute_command_key(SourceCommand::ImportVerilogA.key());
    source_editing::complete_veriloga_files_pick(
        &mut app.source_editing_parts(),
        &[("types.svh", SV_PACKAGE), ("doubler.sv", SV_DOUBLER)],
        None,
    );
    let form = form(&app);
    assert_eq!(form.file_name, "doubler.sv");
    assert_eq!(form.chosen, ["doubler"], "{:?}", form.closure);
    assert_eq!(
        form.closure.edges,
        [("doubler.sv".to_owned(), "types.svh".to_owned())]
    );
    assert!(
        app.state
            .code
            .source_editing
            .veriloga
            .import_queue
            .is_empty()
    );
    let first = app
        .commit_veriloga_import()
        .expect("the selected module becomes a view");
    let ctx = themed_context();
    super::veriloga_design::wait_for_compile(&ctx, &mut app);
    assert_eq!(first.view, "systemverilog");
    let check = |app: &RSpiceApp| {
        let model = &app.state.model;
        let cell = model
            .library_manager
            .get_library(&first.library)
            .unwrap()
            .get_cell(&first.cell)
            .unwrap();
        assert!(cell.get_view("symbol").is_some(), "compile drew a symbol");
        let view = cell.get_view(&first.view).unwrap();
        assert_eq!(view.view_type, ViewType::SystemVerilog);
        let ports = decode_source_view_ports(&view.metadata["veriloga.ports"]).unwrap();
        assert_eq!(
            ports
                .iter()
                .map(|p| (p.name.as_str(), p.direction, p.carrier))
                .collect::<Vec<_>>(),
            [
                ("x", PortDirection::In, PortCarrier::Real),
                ("y", PortDirection::Out, PortCarrier::Real),
            ]
        );
        let bundle = model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(first.clone()))
            .unwrap();
        assert_eq!(bundle.root().logical_path(), "doubler.sv");
        assert_eq!(bundle.file_content("types.svh"), Some(SV_PACKAGE));
        assert_eq!(bundle.root().content(), SV_DOUBLER);
    };
    check(&app);
    let folder = folder_with("systemverilog", &[]);
    let path = folder.join("doubler.rspiceproj");
    save_native(
        &mut app.state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .unwrap();
    drop(app);
    let mut reopened = RSpiceApp::test_instance();
    assert!(reopened.state.load_project_from_path(&path));
    check(&reopened);
    let model = &reopened.state.model;
    let candidate = rspice_app_state::state::library_cell_placement_candidates(
        &model.library_manager,
        &model.workspace,
    )
    .into_iter()
    .find(|candidate| candidate.cell == first.cell && candidate.view == first.view)
    .expect("the saved cell is on the shelf");
    assert!(candidate.ready, "{}", candidate.unavailable_reason);
    drop(reopened);
    let _ = std::fs::remove_dir_all(folder);
}

/// A folder of its own under the system's temporary directory, holding
/// `files`.
fn folder_with(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
    let folder = std::env::temp_dir().join(format!(
        "rspice-veriloga-import-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).expect("the folder is created");
    for (file, contents) in files {
        std::fs::write(folder.join(file), contents).expect("the file is written");
    }
    folder
}

/// Where the frame's accessibility tree places `name`.
pub(super) fn named(output: &egui::FullOutput, name: &str) -> Option<egui::Rect> {
    output
        .platform_output
        .accesskit_update
        .iter()
        .flat_map(|update| update.nodes.iter())
        .find(|(_, node)| node.label() == Some(name) || node.value() == Some(name))
        .and_then(|(_, node)| node.bounds())
        .map(|bounds| {
            egui::Rect::from_min_max(
                egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
            )
        })
}

/// Settle the frame, then press and release the pointer on `name`.
pub(super) fn click(ctx: &egui::Context, app: &mut RSpiceApp, name: &str) {
    frame(ctx, app, DESKTOP);
    let output = frame(ctx, app, DESKTOP);
    let at = named(&output, name)
        .unwrap_or_else(|| panic!("nothing on screen is named {name:?}"))
        .center();
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame_with(
        ctx,
        app,
        DESKTOP,
        vec![egui::Event::PointerMoved(at), button(true)],
    );
    frame_with(ctx, app, DESKTOP, vec![button(false)]);
}

fn form(
    app: &RSpiceApp,
) -> rspice_app_code::workbench::documents::source_editing::VerilogAImportFormState {
    app.state
        .code
        .source_editing
        .veriloga
        .import_form
        .clone()
        .expect("the import form is open")
}

fn bundle_files(app: &RSpiceApp, reference: &CellViewRef) -> Vec<(String, String)> {
    let bundle = app
        .state
        .model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&ProjectSourceOwner::cell_view(reference.clone()))
        .expect("the view has a source");
    bundle
        .files()
        .iter()
        .map(|file| (file.logical_path().to_owned(), file.content().to_owned()))
        .collect()
}

/// A root picked from its folder brings the files it includes from beside
/// it. One its folder lacks is listed as missing, the import waits for it,
/// and Locate makes the folder it is found in an include folder of the
/// source. The view is kept in the file it was read from.
#[test]
fn a_root_import_reads_its_includes_from_its_folder_and_a_missing_one_is_located() {
    let folder = folder_with("locate", &[("gainer.va", ROOT), ("params.inc", PARAMS)]);
    let elsewhere = folder_with("locate-elsewhere", &[("body.inc", BODY)]);
    let mut app = open_project_app();
    let ctx = themed_context();
    let sources = app.state.model.workspace.content.project_sources.clone();

    app.execute_command_key(SourceCommand::ImportVerilogA.key());
    source_editing::complete_veriloga_files_pick(
        &mut app.source_editing_parts(),
        &[("gainer.va", ROOT)],
        Some(&folder),
    );

    let listed = form(&app)
        .closure
        .files
        .into_iter()
        .map(|file| (file.path, file.include))
        .collect::<Vec<_>>();
    assert_eq!(
        listed,
        [
            ("disciplines.vams".to_owned(), ImportedInclude::BuiltIn),
            ("params.inc".to_owned(), ImportedInclude::Found),
            (
                "body.inc".to_owned(),
                ImportedInclude::Missing {
                    included_by: "gainer.va".to_owned()
                }
            ),
        ]
    );
    frame(&ctx, &mut app, DESKTOP);
    let output = frame(&ctx, &mut app, DESKTOP);
    assert!(
        named(&output, "Locate body.inc, which gainer.va includes.").is_some(),
        "the status says which file the import waits for"
    );
    assert!(app.commit_veriloga_import().is_err());
    assert_eq!(app.state.model.workspace.content.project_sources, sources);

    click(&ctx, &mut app, "Locate…");
    assert!(app.state.code.source_editing.veriloga.import_requested);
    assert_eq!(form(&app).locating.as_deref(), Some("body.inc"));
    source_editing::complete_veriloga_files_pick(
        &mut app.source_editing_parts(),
        &[("body.inc", BODY)],
        Some(&elsewhere),
    );

    let located = form(&app);
    assert_eq!(located.closure.missing().count(), 0);
    assert_eq!(located.include_folders, [elsewhere.clone()]);
    let first = app.commit_veriloga_import().expect("the cell is created");
    assert_eq!(first.cell, "gainer");
    let bundle = app
        .state
        .model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&ProjectSourceOwner::cell_view(first.clone()))
        .expect("the view has a source");
    // An unsaved project has no folder to copy into: the view uses the
    // file where it is.
    assert_eq!(bundle.file(), Some(folder.join("gainer.va").as_path()));
    let texts = bundle_files(&app, &first)
        .into_iter()
        .map(|(_, text)| text)
        .collect::<Vec<_>>();
    assert!(texts.iter().any(|text| text == PARAMS), "{texts:?}");
    assert!(texts.iter().any(|text| text == BODY), "{texts:?}");
    let _ = std::fs::remove_dir_all(folder);
    let _ = std::fs::remove_dir_all(elsewhere);
}

/// A file outside the project folder is copied in with the include beside
/// it, and the view refers to the copy; a file the project folder already
/// has is never written over, and the dialog says how to go on.
#[test]
fn an_import_copies_into_the_project_folder_and_never_writes_over_a_file() {
    let folder = folder_with(
        "copy",
        &[
            ("gainer.va", ROOT),
            ("params.inc", PARAMS),
            ("body.inc", BODY),
        ],
    );
    let project = folder_with("copy-project", &[]);
    let mut app = open_project_app();
    app.state
        .model
        .workspace
        .content
        .project
        .set_path(project.join("copy.rspiceproj"));
    let ctx = themed_context();

    app.execute_command_key(SourceCommand::ImportVerilogA.key());
    source_editing::complete_veriloga_files_pick(
        &mut app.source_editing_parts(),
        &[("gainer.va", ROOT)],
        Some(&folder),
    );
    assert!(form(&app).copy, "the copy is ticked at first");
    let first = app.commit_veriloga_import().expect("the cell is created");
    for file in ["gainer.va", "params.inc", "body.inc"] {
        assert!(project.join(file).is_file(), "{file} is copied");
    }
    let bundle = app
        .state
        .model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&ProjectSourceOwner::cell_view(first))
        .expect("the view has a source");
    assert_eq!(
        bundle.file(),
        Some(std::path::Path::new("gainer.va")),
        "the copy, by its path from the project folder"
    );

    std::fs::write(folder.join("gainer.va"), ROOT.replace("gainer", "again")).unwrap();
    let held = std::fs::read_to_string(project.join("gainer.va")).unwrap();
    app.execute_command_key(SourceCommand::ImportVerilogA.key());
    source_editing::complete_veriloga_files_pick(
        &mut app.source_editing_parts(),
        &[("gainer.va", &ROOT.replace("gainer", "again"))],
        Some(&folder),
    );
    frame(&ctx, &mut app, DESKTOP);
    let output = frame(&ctx, &mut app, DESKTOP);
    assert!(
        named(
            &output,
            "The project folder already has gainer.va. Untick the copy to use this file where it is."
        )
        .is_some(),
        "the dialog names the clash"
    );
    assert!(app.commit_veriloga_import().is_err());
    assert_eq!(
        std::fs::read_to_string(project.join("gainer.va")).unwrap(),
        held,
        "nothing is written over"
    );
    let _ = std::fs::remove_dir_all(folder);
    let _ = std::fs::remove_dir_all(project);
}

/// A drop of several files is one import per root: a file a dropped root
/// includes is that root's, not a root of its own, and each root's form
/// opens once the one before it is done.
#[test]
fn a_multi_file_drop_imports_each_root_with_the_files_it_includes() {
    let mut app = open_project_app();
    let other = "`include \"disciplines.vams\"\nmodule other(p, n);\n  inout p, n;\n  electrical p, n;\n  analog I(p, n) <+ V(p, n);\nendmodule\n";
    let dropped = [
        ("params.inc", PARAMS),
        ("gainer.va", ROOT),
        ("body.inc", BODY),
        ("other.vams", other),
    ]
    .into_iter()
    .map(|(name, contents)| source_editing::PickedSource {
        name: name.to_owned(),
        contents: contents.to_owned(),
        folder: None,
    })
    .collect();

    source_editing::import_dropped_veriloga_sources(
        &app.state.model,
        &mut app.state.code.source_editing.veriloga,
        dropped,
    )
    .expect("the drop is read");

    let first = form(&app);
    assert_eq!(first.file_name, "gainer.va");
    assert_eq!(first.closure.missing().count(), 0);
    assert_eq!(
        app.state.code.source_editing.veriloga.import_queue.len(),
        1,
        "the other root waits its turn"
    );
    app.commit_veriloga_import().expect("gainer is created");
    assert_eq!(form(&app).file_name, "other.vams");
    app.commit_veriloga_import().expect("other is created");
    assert!(app.state.code.source_editing.veriloga.import_form.is_none());
}

/// An import of a file declaring two modules compiles both: each cell has
/// the symbol and the parameters its module declares, not only the one
/// opened first.
#[test]
fn an_import_compiles_every_module_it_makes_a_cell_for() {
    let mut app = open_project_app();
    let two = "`include \"disciplines.vams\"\nmodule first_gain(a, b);\n  inout a, b;\n  electrical a, b;\n  parameter real g = 2;\n  analog I(a, b) <+ g * V(a, b);\nendmodule\nmodule second_gain(p, n);\n  inout p, n;\n  electrical p, n;\n  parameter real k = 3;\n  analog I(p, n) <+ k * V(p, n);\nendmodule\n";
    source_editing::import_dropped_veriloga_sources(
        &app.state.model,
        &mut app.state.code.source_editing.veriloga,
        vec![source_editing::PickedSource {
            name: "two.va".to_owned(),
            contents: two.to_owned(),
            folder: None,
        }],
    )
    .expect("the drop is read");
    let form = app
        .state
        .code
        .source_editing
        .veriloga
        .import_form
        .as_mut()
        .expect("the import form opens");
    form.chosen = vec!["first_gain".to_owned(), "second_gain".to_owned()];
    let library = form.library.clone();
    app.commit_veriloga_import().expect("the cells are created");
    let ctx = themed_context();
    crate::feature_tests::code::veriloga_design::wait_for_compile(&ctx, &mut app);
    for cell in ["first_gain", "second_gain"] {
        let cell_record = app
            .state
            .model
            .library_manager
            .get_library(&library)
            .and_then(|library| library.get_cell(cell))
            .expect("the cell exists");
        assert!(
            cell_record.get_view("symbol").is_some(),
            "{cell} has the symbol its compile drew"
        );
        let view = cell_record.get_view("veriloga").expect("the view exists");
        assert!(
            view.metadata.keys().any(|key| key.contains("parameter")),
            "{cell} keeps its module's parameters: {:?}",
            view.metadata.keys().collect::<Vec<_>>()
        );
    }
}
