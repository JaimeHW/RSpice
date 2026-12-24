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

/// A shared compile must use each instance's own inspector spelling in
/// both the analog equation and the messages retained in the Run console.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_instance_query_matches_the_inspector_and_run_console() {
    use crate::feature_tests::engineer::{Engineer, pin};
    use egui::accesskit::Role;
    use rspice_app_state::state::Point;

    let mut e = Engineer::new_project("identity");
    e.module(
        "reporter",
        "Verilog-A",
        r#"`include "disciplines.vams"
module reporter(p,n);
  inout p,n; electrical p,n;
  analog begin
    @(initial_step) $display("reported %m %s", $simparam$str("instance"));
    V(p,n) <+ ($simparam$str("instance") == "X1");
  end
endmodule
"#,
    );
    e.top_sheet();
    for (x, name, node) in [(160, "X1", "first"), (560, "X2", "second")] {
        let block = e.place("reporter", "reporter", (x, 200), &[("Name", name)]);
        e.tap(Point::new(x, 200));
        let inspector = e
            .step(Vec::new())
            .iter()
            .find(|c| c.role == Role::TextInput && c.label == "Name")
            .unwrap();
        assert_eq!(inspector.value, name);
        e.escape();
        e.label(pin(&block, "p"), node);
        e.ground(pin(&block, "n"));
        let load = e.place(
            "resistor",
            "Resistor",
            (x + 200, 200),
            &[("Resistance, Ω", "1k")],
        );
        e.connect(&load, &[node, "0"]);
    }
    e.transient("100p", "2n");
    let run = e.run();
    for (name, node, expected) in [("X1", "first", 1.), ("X2", "second", 0.)] {
        let message = format!("reported {name} {name}");
        assert!(
            run.log
                .lines()
                .iter()
                .any(|row| row.message.contains(&message)),
            "missing {message}: {:?}",
            run.log.lines()
        );
        let volts = e.measure(&format!("avg(V({node}), 1n, 1.5n)"));
        assert!((volts - expected).abs() < 1e-8, "{name} produced {volts} V");
    }
}

/// Exercise the same source bundle through import, two independent edits
/// and a new application. Both bus lanes contribute with different signs.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn imported_bus_table_recompiles_after_resource_edits_and_reopen() {
    use crate::feature_tests::engineer::{Engineer, kept, pin};
    use crate::workbench::app::veriloga_design_tests::open_in_design;
    use rspice_app_state::state::{Bus, BusDeclaration, Point};

    const HDL: &str = r#"`include "disciplines.vams"
module readcurve(d,y);
  input [1:0] d; output y;
  electrical [1:0] d; electrical y;
  (* units="V/V" *) parameter real gain = 1;
`include "scale.inc"
  analog begin
    @(initial_step) $display("readcurve gain=%g", gain);
    V(y) <+ gain * scale * $table_model(V(d[1],d[0]), "curve.tbl", "1");
  end
endmodule
module drivepair(d);
  output [1:0] d; electrical [1:0] d;
  analog begin V(d[1]) <+ 1; V(d[0]) <+ 0.25; end
endmodule
"#;
    let mut e = Engineer::new_project("tabulated");
    let app = &mut e.replay.app;
    app.execute_command_key(SourceCommand::ImportVerilogA.key());
    source_editing::complete_veriloga_files_pick(
        &mut app.source_editing_parts(),
        &[
            ("pair.va", HDL),
            ("scale.inc", "localparam real scale = 2;\n"),
        ],
        None,
    );
    assert_eq!(
        form(app).closure.missing().next().unwrap().path,
        "curve.tbl"
    );
    assert!(app.commit_veriloga_import().is_err());
    source_editing::request_veriloga_import_locate(
        &mut app.state.code.source_editing.veriloga,
        "curve.tbl",
    );
    source_editing::complete_veriloga_files_pick(
        &mut app.source_editing_parts(),
        &[("curve.tbl", "0 0\n1 1\n")],
        None,
    );
    let view = app.commit_veriloga_import().expect("both cells import");
    super::veriloga_design::wait_for_compile(&themed_context(), app);
    let top = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();

    e.top_sheet();
    let drive = e.place("drivepair", "drivepair", (160, 240), &[]);
    let read = e.place("readcurve", "readcurve", (480, 240), &[("gain, V/V", "2")]);
    assert_eq!(
        read.iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["d[1:0]", "y"]
    );
    let (from, to) = (pin(&drive, "d[1:0]"), pin(&read, "d[1:0]"));
    let mut path = vec![from, Point::new(320, from.y), Point::new(320, to.y), to];
    path.dedup();
    let sheet = &mut e.replay.app.state.model.schematic;
    let id = sheet.next_id();
    let bus = Bus::new(id, path, Some(BusDeclaration::parse("DATA[1:0]").unwrap())).unwrap();
    sheet.document_mut_for_test().buses.push(bus);
    e.label(pin(&read, "y"), "out");
    let load = e.place(
        "resistor",
        "Resistor",
        (760, 240),
        &[("Resistance, Ω", "1k")],
    );
    e.connect(&load, &["out", "0"]);
    e.transient("100p", "2n");

    let check = |e: &mut Engineer, expected: f64| {
        let run = e.run();
        assert!(
            run.log
                .lines()
                .iter()
                .any(|r| r.message.contains("readcurve gain=2")),
            "{:?}",
            run.log.lines()
        );
        let wave = run
            .analyses
            .iter()
            .flat_map(|a| a.waveforms.iter())
            .find(|wave| wave.name.eq_ignore_ascii_case("V(out)"))
            .expect("save V(out)");
        let samples = wave.y.samples(..).collect::<Vec<_>>();
        assert!(
            !samples.is_empty() && samples.iter().all(|v| (v - expected).abs() < 1e-8),
            "expected {expected}, got {samples:?}"
        );
    };
    check(&mut e, 3.0);
    for (path, text, expected) in [
        ("scale.inc", "localparam real scale = 3;\n", 4.5),
        ("curve.tbl", "0 0\n1 2\n", 9.0),
    ] {
        let app = &mut e.replay.app;
        open_in_design(&mut app.state, &view);
        let selected = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
        assert!(
            source_editing::replace_selected_veriloga_file(
                &mut app.source_editing_parts(),
                &selected,
                path,
                text.to_owned()
            )
            .unwrap()
        );
        assert!(app.state.model.veriloga_changed_since_shown_run());
        open_in_design(&mut app.state, &top);
        check(&mut e, expected);
    }
    let output = "avg(V(out), 1n, 1.5n)";
    assert!((e.measure(output) - 9.0).abs() < 1e-8);
    let mut reopened = e.reopened();
    assert!((kept(&reopened, output) - 9.0).abs() < 1e-8);
    open_in_design(&mut reopened.state, &top);
    e.replay.app = reopened;
    check(&mut e, 9.0);
}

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
        .filter(|(_, node)| node.label() == Some(name) || node.value() == Some(name))
        .min_by_key(|(_, node)| node.role() != egui::accesskit::Role::TextInput)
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

#[test]
fn import_section_headers_share_a_rule_and_take_clicks_to_the_window_edge() {
    let mut app = open_project_app();
    let ctx = themed_context();
    let source = "`include \"disciplines.vams\"\nmodule gain; endmodule\n";
    app.execute_command_key(SourceCommand::ImportVerilogA.key());
    source_editing::complete_veriloga_files_pick(
        &mut app.source_editing_parts(),
        &[("gain.va", source)],
        None,
    );
    frame(&ctx, &mut app, DESKTOP);
    let output = frame(&ctx, &mut app, DESKTOP);
    let settings = named(&output, "Preprocessor settings").unwrap();
    let files = named(&output, "Dependencies, 1 file").unwrap();
    let right =
        named(&output, "Create cells").unwrap().right() + rspice_ui_kit::widgets::DIALOG_BODY_INSET;
    assert!(
        (settings.right() - right).abs() <= 1.0,
        "{settings:?}, edge {right}"
    );
    assert!((settings.center().x - DESKTOP.x * 0.5).abs() <= 1.0);
    assert_eq!(settings.x_range(), files.x_range());
    assert!((settings.bottom() - files.top()).abs() <= 1.0);
    let edge = egui::pos2(files.left() + 2.0, files.center().y);
    let button = |pressed| egui::Event::PointerButton {
        pos: edge,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![egui::Event::PointerMoved(edge), button(true)],
    );
    frame_with(&ctx, &mut app, DESKTOP, vec![button(false)]);
    assert!(form(&app).dependencies_open);
}

#[test]
fn import_tables_touch_and_the_source_folder_has_equal_padding() {
    let mut app = open_project_app();
    let ctx = themed_context();
    let source = "`include \"disciplines.vams\"\nmodule gain; endmodule\n";
    let folder = folder_with("layout", &[("gain.va", source)]);
    app.execute_command_key(SourceCommand::ImportVerilogA.key());
    source_editing::complete_veriloga_files_pick(
        &mut app.source_editing_parts(),
        &[("gain.va", source)],
        Some(&folder),
    );
    click(&ctx, &mut app, "Preprocessor settings");
    frame(&ctx, &mut app, DESKTOP);
    let output = frame(&ctx, &mut app, DESKTOP);
    std::fs::remove_file(folder.join("gain.va")).unwrap();
    std::fs::remove_dir(folder).unwrap();

    let heading = |name: &str| {
        output
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .map(|(_, node)| node)
            .find(|node| {
                node.role() == egui::accesskit::Role::Heading && node.label() == Some(name)
            })
            .and_then(|node| node.bounds())
            .unwrap_or_else(|| panic!("no visible heading for {name}"))
            .y0 as f32
    };
    let bounds = |name: &str| named(&output, name).unwrap_or_else(|| panic!("missing {name}"));
    let folder = bounds("Source folder");
    let above = folder.top() - bounds("Preprocessor settings").bottom();
    let below = heading("Include folders") - folder.bottom();
    assert!(
        above > 0.0 && (above - below).abs() < 1.0,
        "above {above}, below {below}"
    );
    for (table, next) in [
        ("Include folders", "Defines"),
        ("Defines", "Undefines"),
        ("Undefines", "Dependencies, 1 file"),
    ] {
        let gap = heading(next) - bounds(table).bottom();
        assert!(gap.abs() < 1.0, "{gap} points between {table} and {next}");
    }
}

#[test]
fn import_filters_modules_without_changing_hidden_selections() {
    let mut app = open_project_app();
    let ctx = themed_context();
    let source = (0..12)
        .map(|i| format!("module stage_{i}; endmodule\n"))
        .collect::<String>();
    app.execute_command_key(SourceCommand::ImportVerilogA.key());
    source_editing::complete_veriloga_files_pick(
        &mut app.source_editing_parts(),
        &[("stages.va", &source)],
        None,
    );
    assert_eq!(form(&app).chosen.len(), 12);
    click(&ctx, &mut app, "Filter modules");
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![egui::Event::Text("STAGE_1".into())],
    );
    click(&ctx, &mut app, "None");
    let selected = form(&app).chosen;
    assert_eq!(selected.len(), 9);
    assert!(selected.iter().all(|name| !name.starts_with("stage_1")));
    click(&ctx, &mut app, "All");
    assert_eq!(form(&app).chosen.len(), 12);
}

#[test]
fn import_exposes_a_deselected_module_when_a_macro_hides_the_other_one() {
    let mut app = open_project_app();
    let ctx = themed_context();
    let source =
        "module amplifier; endmodule\n`ifndef HIDE_SENSOR\nmodule sensor; endmodule\n`endif\n";
    app.execute_command_key(SourceCommand::ImportVerilogA.key());
    source_editing::complete_veriloga_files_pick(
        &mut app.source_editing_parts(),
        &[("amplifier.va", source)],
        None,
    );
    click(&ctx, &mut app, "amplifier");
    assert_eq!(form(&app).chosen, ["sensor"]);
    click(&ctx, &mut app, "Preprocessor settings");
    click(&ctx, &mut app, "Defines");
    let idle = frame(&ctx, &mut app, DESKTOP);
    let editor = named(&idle, "Defines").unwrap();
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![egui::Event::Text("HIDE_SENSOR=1".into())],
    );
    let pending = frame(&ctx, &mut app, DESKTOP);
    assert_eq!(named(&pending, "Defines"), Some(editor));
    assert!(
        pending
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some("sensor") && node.is_disabled())
    );
    assert!(app.commit_veriloga_import().is_err());
    // egui advances the synthetic clock each frame. No refresh click is needed.
    for _ in 0..32 {
        if !form(&app).survey_pending {
            break;
        }
        frame(&ctx, &mut app, DESKTOP);
    }
    let updated = form(&app);
    assert!(!updated.survey_pending);
    assert_eq!(updated.closure.modules.unwrap().len(), 1);
    assert!(updated.chosen.is_empty());
    click(&ctx, &mut app, "amplifier");
    assert_eq!(form(&app).chosen, ["amplifier"]);
    let view = app.commit_veriloga_import().unwrap();
    assert_eq!(view.cell, "amplifier");
    let bundle = app
        .state
        .model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&ProjectSourceOwner::cell_view(view))
        .unwrap();
    let saved =
        rspice_simulation::project_veriloga::build_profile::resolve_veriloga_build_profile(bundle)
            .unwrap();
    assert_eq!(saved.profile.preprocessor.defines["HIDE_SENSOR"], "1");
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

/// An error that stops two modules of one source, each a cell of its own, is
/// one row in Problems.
#[test]
fn an_error_two_modules_of_a_file_share_is_listed_once() {
    use rspice_app_state::workbench::app_state::diagnostic_store::listing::listing;

    let mut app = open_project_app();
    let two = "`include \"disciplines.vams\"\nmodule first_gain(a, b);\n  inout a, b;\n  electrical a, b;\n  analog I(a, b) <+ gg * V(a, b);\nendmodule\nmodule second_gain(p, n);\n  inout p, n;\n  electrical p, n;\n  parameter real k = 3;\n  analog I(p, n) <+ k * V(p, n);\nendmodule\n";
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
    app.state
        .code
        .source_editing
        .veriloga
        .import_form
        .as_mut()
        .expect("the import form opens")
        .chosen = vec!["first_gain".to_owned(), "second_gain".to_owned()];
    app.commit_veriloga_import().expect("the cells are created");
    let ctx = themed_context();
    crate::feature_tests::code::veriloga_design::wait_for_compile(&ctx, &mut app);
    assert_eq!(
        app.state
            .code
            .source_editing
            .veriloga
            .compiles
            .listed()
            .len(),
        2,
        "both modules have been compiled"
    );

    let listed = listing(&app.state);
    let errors = (0..listed.len())
        .filter_map(|row| listed.row(row))
        .map(|row| (row.subject, row.location, row.message.to_owned()))
        .collect::<Vec<_>>();
    assert_eq!(errors.len(), 1, "{errors:#?}");
}
