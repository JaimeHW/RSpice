//! Build settings: a Verilog-A view's build profile as a form, driven the way
//! a reader drives it — opened from its command, filled in, saved, and read
//! back from the profile document it wrote.

use rspice_ui_kit::raster::HeadlessContext as _;
use std::collections::BTreeMap;

use super::veriloga_design::wait_for_compile;
use super::veriloga_interface::compile_and_publish;
use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{
    DESKTOP, add_veriloga_cell, frame_with, open_in_design, open_project_app, themed_context,
};
use rspice_app_code::workbench::app::dialogs::veriloga_build_settings::{
    VerilogABuildSettingsDraft, save_veriloga_build_settings,
};
use rspice_app_code::workbench::code::commands::SourceCommand;
use rspice_app_code::workbench::documents::source_editing;
use rspice_app_state::workbench::app_state::diagnostic_store::listing::listing;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_app_workbench::workbench::localization::{MessageId, UiTextLocale};
use rspice_simulation::project_veriloga::build_profile::resolve_veriloga_build_profile;

/// Two top modules in one file, so the entry module is a real choice.
const TWO_MODULES: &str = "module gain(p, n);\n  inout p, n;\n  electrical p, n;\n  parameter real g = 1m;\n  analog I(p, n) <+ g * V(p, n);\nendmodule\n\nmodule gain_fast(p, n);\n  inout p, n;\n  electrical p, n;\n  parameter real g = 2m;\n  analog I(p, n) <+ g * V(p, n);\nendmodule\n";

/// A module whose conductance only the build profile can supply.
const NEEDS_A_DEFINE: &str = "module gain(p, n);\n  inout p, n;\n  electrical p, n;\n  parameter real g = `GAIN_VALUE;\n  analog I(p, n) <+ g * V(p, n);\nendmodule\n";

/// Save the open form, as the shell's arm does.
fn save(app: &mut RSpiceApp) -> Result<bool, String> {
    let state = &mut app.state;
    save_veriloga_build_settings(
        &mut state.model,
        &mut state.code.source_editing,
        &mut state.code.veriloga_build_settings,
        state.workbench.messages(),
    )
}

fn messages() -> rspice_app_workbench::workbench::localization::MessageCatalog {
    rspice_app_workbench::workbench::localization::MessageCatalog::new(
        UiTextLocale::EnglishUnitedStates,
    )
}

/// A project with the `gain` Verilog-A view open in Design, its source
/// replaced by `source`.
fn veriloga_view_holding(source: &str) -> RSpiceApp {
    let mut app = open_project_app();
    open_gain(&mut app, source);
    app
}

fn open_gain(app: &mut RSpiceApp, source: &str) {
    let (reference, _) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    let selected = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    source_editing::replace_selected_veriloga_file(
        &mut app.source_editing_parts(),
        &selected,
        "model.va",
        source.to_owned(),
    )
    .unwrap();
}

fn draft(app: &mut RSpiceApp) -> &mut VerilogABuildSettingsDraft {
    app.state
        .code
        .veriloga_build_settings
        .as_mut()
        .expect("Build settings is open")
}

/// The accessibility node the frame drew and named `name`, if any.
fn node<'a>(output: &'a egui::FullOutput, name: &str) -> Option<&'a egui::accesskit::Node> {
    named_nodes(output, name).next()
}

/// The text field the frame drew and named `name`, if any.
fn field_node<'a>(output: &'a egui::FullOutput, name: &str) -> Option<&'a egui::accesskit::Node> {
    named_nodes(output, name).find(|node| node.role() == egui::accesskit::Role::TextInput)
}

fn named_nodes<'a>(
    output: &'a egui::FullOutput,
    name: &str,
) -> impl Iterator<Item = &'a egui::accesskit::Node> {
    output
        .platform_output
        .accesskit_update
        .iter()
        .flat_map(|update| update.nodes.iter())
        .map(|(_, node)| node)
        .filter(move |node| node.label() == Some(name) && node.bounds().is_some())
}

fn node_rect(node: &egui::accesskit::Node) -> egui::Rect {
    let bounds = node.bounds().expect("a named control has bounds");
    egui::Rect::from_min_max(
        egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
        egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
    )
}

/// Press and release the primary button over the control named `name`, where
/// it stands once a window opened this frame has settled.
fn click(ctx: &egui::Context, app: &mut RSpiceApp, name: &str) {
    frame_with(ctx, app, DESKTOP, Vec::new());
    let output = frame_with(ctx, app, DESKTOP, Vec::new());
    let target = field_node(&output, name).or_else(|| node(&output, name));
    let at = node_rect(target.unwrap_or_else(|| panic!("{name} is on screen"))).center();
    frame_with(
        ctx,
        app,
        DESKTOP,
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ],
    );
    frame_with(
        ctx,
        app,
        DESKTOP,
        vec![egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
}

#[test]
fn macro_preview_rebinds_the_sole_replacement_only_after_save() {
    let source =
        "`ifdef FAST\nmodule gain_fast; endmodule\n`else\nmodule gain; endmodule\n`endif\n";
    let mut app = open_project_app();
    let schematic = app.state.model.workspace.content.active_view.clone();
    open_gain(&mut app, source);
    let ctx = themed_context();
    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    assert_eq!(draft(&mut app).modules, ["gain"]);
    draft(&mut app).preprocessing.define_draft = "FAST=1".to_owned();
    frame_with(&ctx, &mut app, DESKTOP, vec![]);
    assert_eq!(draft(&mut app).modules, ["gain_fast"]);
    assert_eq!(draft(&mut app).entry_module, "gain_fast");
    let view = app.state.model.workspace.content.active_view.clone();
    let bound = |app: &RSpiceApp| {
        app.state
            .model
            .library_manager
            .get_library(&view.library)
            .unwrap()
            .get_cell(&view.cell)
            .unwrap()
            .get_view(&view.view)
            .unwrap()
            .metadata["veriloga.module"]
            .to_owned()
    };
    assert_eq!(bound(&app), "gain");
    click(&ctx, &mut app, "Save");
    frame_with(&ctx, &mut app, DESKTOP, vec![]);
    assert_eq!(bound(&app), "gain_fast");
    // Project Undo is routed from the schematic. The source editor owns its text history.
    assert!(app.state.model.can_undo_project_design());
    open_in_design(&mut app.state, &schematic);
    frame_with(&ctx, &mut app, DESKTOP, vec![]);
    assert!(app.command_key_enabled(ids::UNDO));
    app.execute_command_key(ids::UNDO);
    assert_eq!(bound(&app), "gain");
    open_in_design(&mut app.state, &schematic);
    frame_with(&ctx, &mut app, DESKTOP, vec![]);
    assert!(app.command_key_enabled(ids::REDO));
    app.execute_command_key(ids::REDO);
    assert_eq!(bound(&app), "gain_fast");
}

/// The module renamed in its text: the view compiles the name it was bound
/// to, and fails, until the strip's offer is pressed. The new one compiles,
/// and Problems lists nothing of the old one.
#[test]
fn a_renamed_module_is_compiled_by_the_strips_offer() {
    let mut app = veriloga_view_holding(
        "module gain2(p, n);\n  inout p, n;\n  electrical p, n;\n  parameter real g = 1m;\n  analog I(p, n) <+ g * V(p, n);\nendmodule\n",
    );
    let ctx = themed_context();
    let selected = |app: &RSpiceApp| {
        source_editing::selected_veriloga_source_in(&app.state.model)
            .unwrap()
            .selected_module()
            .map(str::to_owned)
    };
    let errors = |app: &RSpiceApp| {
        let listed = listing(&app.state);
        (0..listed.len())
            .filter_map(|row| listed.row(row))
            .map(|row| row.code.to_owned())
            .filter(|code| code.starts_with("VA-"))
            .collect::<Vec<_>>()
    };
    assert_eq!(selected(&app).as_deref(), Some("gain"));
    app.execute_command_key(SourceCommand::CompileVerilogA.key());
    frame_with(&ctx, &mut app, DESKTOP, vec![]);
    wait_for_compile(&ctx, &mut app);
    frame_with(&ctx, &mut app, DESKTOP, vec![]);
    assert_eq!(errors(&app), ["VA-MODULE-SELECTION"]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while node(
        &frame_with(&ctx, &mut app, DESKTOP, vec![]),
        "Compile gain2 instead",
    )
    .is_none()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the strip offers the module the source declares"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    click(&ctx, &mut app, "Compile gain2 instead");
    frame_with(&ctx, &mut app, DESKTOP, vec![]);
    wait_for_compile(&ctx, &mut app);
    let output = frame_with(&ctx, &mut app, DESKTOP, vec![]);

    assert_eq!(selected(&app).as_deref(), Some("gain2"));
    let source = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert!(
        source_editing::veriloga_receipt(&app.state.code.source_editing.veriloga, &source)
            .is_some(),
        "the module compiled"
    );
    assert!(node(&output, "Compile gain2 instead").is_none());
    assert_eq!(errors(&app), [""; 0]);
}

#[test]
fn settings_for_unfinished_sources_can_be_saved_without_compiling() {
    let mut app = veriloga_view_holding("`include \"missing.vh\"\nmodule gain; endmodule\n");
    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    let ctx = themed_context();
    draft(&mut app).checks.hidden_state = false;
    frame_with(&ctx, &mut app, DESKTOP, vec![]);
    let out = frame_with(&ctx, &mut app, DESKTOP, vec![]);
    assert!(node(&out, "Save & compile").unwrap().is_disabled());
    assert!(!node(&out, "Save").unwrap().is_disabled());
    save(&mut app).unwrap();
    let source = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert_eq!(source.selected_module(), Some("gain"));
    let saved = resolve_veriloga_build_profile(source.bundle()).unwrap();
    assert!(!saved.profile.checks.hidden_state);
}

#[test]
fn changing_checks_leaves_other_imported_views_available() {
    let mut app = open_project_app();
    app.execute_command_key(SourceCommand::ImportVerilogA.key());
    source_editing::complete_veriloga_files_pick(
        &mut app.source_editing_parts(),
        &[("gain.va", TWO_MODULES)],
        None,
    );
    let view = app.commit_veriloga_import().unwrap();
    open_in_design(&mut app.state, &view);
    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    draft(&mut app).checks.portability = false;
    save(&mut app).unwrap();
    let source = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert!(!source.bundle().shared_with().is_empty());
    let saved = resolve_veriloga_build_profile(source.bundle()).unwrap();
    assert!(saved.profile.entry_modules.is_empty());
}

#[test]
fn build_settings_reorders_folders_and_edits_macros_in_place() {
    let mut app = veriloga_view_holding(TWO_MODULES);
    let ctx = themed_context();
    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    let fields = &mut draft(&mut app).preprocessing;
    fields.include_paths = vec!["include".into(), "common".into()];
    fields.defines = vec![("WIDTH".into(), "8".into()), ("FAST".into(), "1".into())];
    click(&ctx, &mut app, "Move up common");
    assert_eq!(
        draft(&mut app).preprocessing.include_paths,
        ["common", "include"]
    );
    let key = |key| egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    let footer = |out: &egui::FullOutput| node_rect(node(out, "Save & compile").unwrap());
    let at_rest = footer(&settled_dialog(&mut app, &ctx, DESKTOP));
    click(&ctx, &mut app, "WIDTH=8 Value");
    assert_eq!(footer(&settled_dialog(&mut app, &ctx, DESKTOP)), at_rest);
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![egui::Event::Text("16".into())],
    );
    frame_with(&ctx, &mut app, DESKTOP, vec![key(egui::Key::Escape)]);
    assert_eq!(draft(&mut app).preprocessing.defines[0].1, "8");
    click(&ctx, &mut app, "WIDTH=8 Value");
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![egui::Event::Text("32".into())],
    );
    frame_with(&ctx, &mut app, DESKTOP, vec![key(egui::Key::Enter)]);
    assert_eq!(draft(&mut app).preprocessing.defines[0].1, "32");
    click(&ctx, &mut app, "Defines");
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![egui::Event::Paste("MODE=1==1".into())],
    );
    save(&mut app).unwrap();
    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    let fields = &draft(&mut app).preprocessing;
    assert_eq!(fields.include_paths, ["common", "include"]);
    assert_eq!(fields.defines.len(), 3);
    assert!(fields.defines.contains(&("MODE".into(), "1==1".into())));
    assert!(fields.defines.contains(&("WIDTH".into(), "32".into())));
}

fn settled_dialog(app: &mut RSpiceApp, ctx: &egui::Context, size: egui::Vec2) -> egui::FullOutput {
    for _ in 0..3 {
        frame_with(ctx, app, size, vec![]);
    }
    frame_with(ctx, app, size, vec![])
}

#[test]
fn dragging_an_include_folder_moves_it_without_swapping_the_others() {
    let mut app = veriloga_view_holding(TWO_MODULES);
    let ctx = themed_context();
    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    draft(&mut app).preprocessing.include_paths =
        vec!["include".into(), "models".into(), "local".into()];
    let out = settled_dialog(&mut app, &ctx, DESKTOP);
    let start = node_rect(node(&out, "Drag to reorder local").unwrap()).center();
    let end =
        node_rect(node(&out, "Drag to reorder include").unwrap()).center() - egui::vec2(0., 4.);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![egui::Event::PointerMoved(start), button(start, true)],
    );
    for at in [start.lerp(end, 0.4), end] {
        frame_with(&ctx, &mut app, DESKTOP, vec![egui::Event::PointerMoved(at)]);
    }
    frame_with(&ctx, &mut app, DESKTOP, vec![button(end, false)]);
    assert_eq!(
        draft(&mut app).preprocessing.include_paths,
        ["local", "include", "models"]
    );
}

#[test]
fn only_the_entries_scroll_after_five_folders_and_the_footer_stays_visible() {
    let mut app = veriloga_view_holding(TWO_MODULES);
    let ctx = themed_context();
    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    let folders = |n| (1..=n).map(|i| format!("folder_{i}")).collect();
    let field = |out: &egui::FullOutput| node_rect(field_node(out, "Include folders").unwrap());
    let save = |out: &egui::FullOutput| node_rect(node(out, "Save & compile").unwrap());
    draft(&mut app).preprocessing.include_paths = folders(5);
    let five = settled_dialog(&mut app, &ctx, DESKTOP);
    draft(&mut app).preprocessing.include_paths = folders(30);
    let many = settled_dialog(&mut app, &ctx, DESKTOP);
    assert!((field(&five).top() - field(&many).top()).abs() <= 1.0);
    assert!((save(&five).bottom() - save(&many).bottom()).abs() <= 1.0);
    let third = node_rect(node(&many, "folder_3").unwrap()).center();
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![
            egui::Event::PointerMoved(third),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0., -620.),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
            },
        ],
    );
    for _ in 0..25 {
        frame_with(&ctx, &mut app, DESKTOP, vec![]);
    }
    let scrolled = settled_dialog(&mut app, &ctx, DESKTOP);
    let last = node_rect(node(&scrolled, "folder_30").unwrap());
    assert!(
        last.center().y < field(&scrolled).top(),
        "last folder {last:?} must be visible"
    );
    assert_eq!(field(&scrolled), field(&many));
    assert_eq!(save(&scrolled), save(&many));
    let size = egui::vec2(720., 420.);
    let small = settled_dialog(&mut app, &ctx, size);
    assert!(save(&small).bottom() <= size.y && save(&small).top() > 0.);
}

/// Every field the form shows is written to the profile document and read
/// back from it: what the form saves is what the next form opens on.
#[test]
fn build_settings_round_trips_every_field_through_the_profile_document() {
    let mut app = veriloga_view_holding(TWO_MODULES);
    assert!(app.command_key_enabled(SourceCommand::VerilogABuildSettings.key()));
    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());

    let form = draft(&mut app);
    assert_eq!(form.modules, ["gain", "gain_fast"]);
    assert_eq!(form.entry_module, "gain", "the module the view binds");
    form.entry_module = "gain_fast".to_owned();
    form.preprocessing.include_paths = vec!["include".to_owned(), "models/common".to_owned()];
    form.preprocessing.defines = vec![("WIDTH".to_owned(), "8".to_owned())];
    // Still in its field: Save takes it rather than dropping it.
    form.preprocessing.define_draft = "FAST".to_owned();
    form.checks.convergence = false;
    form.checks.portability = false;

    assert!(save(&mut app).expect("the save is made"));
    assert!(app.state.code.veriloga_build_settings.is_none());

    let selected = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    let resolved = resolve_veriloga_build_profile(selected.bundle()).unwrap();
    assert_eq!(
        resolved.logical_path.as_deref(),
        Some(".rspice/veriloga-build.toml"),
        "a source on the built-in defaults gains the profile document"
    );
    assert!(
        selected
            .bundle()
            .is_build_profile(".rspice/veriloga-build.toml")
    );
    let profile = resolved.profile;
    assert_eq!(profile.entry_modules, ["gain_fast"]);
    assert_eq!(profile.include_paths, ["include", "models/common"]);
    assert_eq!(
        profile.preprocessor.defines,
        BTreeMap::from([
            ("FAST".to_owned(), String::new()),
            ("WIDTH".to_owned(), "8".to_owned()),
        ])
    );
    assert!(profile.preprocessor.undefines.is_empty());
    assert!(profile.checks.units_and_ranges);
    assert!(!profile.checks.convergence);
    assert!(profile.checks.discontinuities);
    assert!(profile.checks.hidden_state);
    assert!(!profile.checks.portability);
    assert_eq!(
        selected.selected_module(),
        Some("gain_fast"),
        "the view compiles the entry module chosen"
    );

    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    let reread = draft(&mut app);
    assert_eq!(reread.entry_module, "gain_fast");
    assert_eq!(
        reread.preprocessing.include_paths,
        ["include", "models/common"]
    );
    assert_eq!(
        reread.preprocessing.defines,
        [
            ("FAST".to_owned(), String::new()),
            ("WIDTH".to_owned(), "8".to_owned()),
        ]
    );
    assert_eq!(reread.checks, profile.checks);
}

/// Another entry module moves the profile and the view's binding together,
/// as one step: one Undo puts both back, and one Redo makes both again.
#[test]
fn one_undo_takes_back_the_entry_module_in_the_profile_and_the_binding() {
    let mut app = veriloga_view_holding(TWO_MODULES);
    let before = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert_eq!(before.selected_module(), Some("gain"));
    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    draft(&mut app).entry_module = "gain_fast".to_owned();
    assert!(save(&mut app).unwrap());

    let saved = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert_eq!(saved.selected_module(), Some("gain_fast"));
    let profile = resolve_veriloga_build_profile(saved.bundle())
        .unwrap()
        .profile;
    assert_eq!(profile.entry_modules, ["gain_fast"]);

    assert!(app.command_key_enabled(ids::UNDO));
    app.execute_command_key(ids::UNDO);
    let undone = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert_eq!(
        undone.selected_module(),
        Some("gain"),
        "the binding is back"
    );
    assert_eq!(
        undone.bundle().closure_digest(),
        before.bundle().closure_digest(),
        "the profile is back"
    );
    assert!(
        resolve_veriloga_build_profile(undone.bundle())
            .unwrap()
            .logical_path
            .is_none(),
        "the profile document the save added is gone"
    );

    assert!(app.command_key_enabled(ids::REDO));
    app.execute_command_key(ids::REDO);
    let redone = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert_eq!(redone.selected_module(), Some("gain_fast"));
    assert_eq!(
        redone.bundle().closure_digest(),
        saved.bundle().closure_digest()
    );
}

/// Ctrl+Z that puts back the source from before the save drops what the
/// compile of the saved source proved by the end of the frame the key
/// arrived in: the step raises the request, and it is answered as Undo
/// returns. The key is pressed on the project's schematic, as a source view
/// keeps Ctrl+Z for its own editor; Undo brings the cell view it restores
/// to the front.
#[test]
fn undoing_build_settings_voids_the_compile_evidence_in_its_frame() {
    let mut app = open_project_app();
    let schematic = app.state.model.workspace.content.active_view.clone();
    let (reference, _) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    let selected = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    source_editing::replace_selected_veriloga_file(
        &mut app.source_editing_parts(),
        &selected,
        "model.va",
        TWO_MODULES.to_owned(),
    )
    .unwrap();
    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    draft(&mut app).entry_module = "gain_fast".to_owned();
    assert!(save(&mut app).unwrap());
    compile_and_publish(&mut app);
    open_in_design(&mut app.state, &schematic);
    assert_eq!(
        app.state.model.workspace.content.active_view_type(),
        Some(rspice_app_state::state::ViewType::Schematic)
    );
    assert!(
        app.state
            .code
            .source_editing
            .veriloga
            .compiles
            .latest_receipt()
            .is_some()
    );

    let z = |pressed| egui::Event::Key {
        key: egui::Key::Z,
        physical_key: Some(egui::Key::Z),
        pressed,
        repeat: false,
        modifiers: egui::Modifiers {
            ctrl: true,
            command: true,
            ..egui::Modifiers::NONE
        },
    };
    let _ = themed_context().run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DESKTOP)),
            events: vec![z(true), z(false)],
            ..Default::default()
        },
        |ui| eframe::App::ui(&mut app, ui, &mut eframe::Frame::_new_kittest()),
    );

    assert!(
        !app.state.model.can_undo_project_design() && app.state.model.can_redo_project_design(),
        "Ctrl+Z took the save back"
    );
    let compiles = &app.state.code.source_editing.veriloga.compiles;
    let key = source_editing::VerilogAModuleKey::of_receipt(
        compiles
            .latest_receipt()
            .expect("the compile is kept as its module's last"),
    );
    let bundle = app
        .state
        .model
        .workspace
        .content
        .project_sources
        .get_bundle(key.bundle_id)
        .expect("the source");
    assert_eq!(
        compiles.standing(bundle, &key),
        source_editing::VerilogAModuleStanding::Edited,
        "the compile of the saved source no longer stands"
    );
}

/// The step never overwrites a later edit: once the source is edited after
/// the save, Undo leaves both the source and the binding alone.
#[test]
fn build_settings_undo_refuses_after_a_later_source_edit() {
    let mut app = veriloga_view_holding(TWO_MODULES);
    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    draft(&mut app).entry_module = "gain_fast".to_owned();
    assert!(save(&mut app).unwrap());
    let saved = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    let edited = format!("{TWO_MODULES}// edited after the save\n");
    source_editing::replace_selected_veriloga_file(
        &mut app.source_editing_parts(),
        &saved,
        "model.va",
        edited,
    )
    .unwrap();
    let later = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();

    assert!(!app.state.model.can_undo_project_design());
    app.execute_command_key(ids::UNDO);
    let after = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert_eq!(
        after.bundle().closure_digest(),
        later.bundle().closure_digest()
    );
    assert_eq!(after.selected_module(), Some("gain_fast"));
}

/// Save on a read-only project is refused, and nothing is written; the form
/// still opens there, to be read.
#[test]
fn build_settings_save_is_refused_on_a_read_only_project() {
    let mut app = veriloga_view_holding(TWO_MODULES);
    app.state.model.safe_mode.activate(
        rspice_app_state::state::write_policy::LocalSafeModeOptions {
            open_project_read_only: true,
            ..Default::default()
        },
        String::new(),
    );
    assert!(app.command_key_enabled(SourceCommand::VerilogABuildSettings.key()));
    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    let before = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    draft(&mut app).checks.convergence = false;

    let refusal = save(&mut app).expect_err("read-only refuses");
    assert_eq!(
        refusal,
        messages().text(MessageId::VerilogABuildSettingsReadOnly)
    );
    let after = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert_eq!(
        after.bundle().closure_digest(),
        before.bundle().closure_digest()
    );
    assert!(
        app.state.code.veriloga_build_settings.is_some(),
        "the form stays open"
    );

    // The form says why, and offers neither save.
    let ctx = themed_context();
    frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    let output = frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    for verb in [
        MessageId::VerilogABuildSettingsSave,
        MessageId::VerilogABuildSettingsPrimary,
    ] {
        let button = node(&output, &messages().text(verb)).expect("the footer is drawn");
        assert!(
            button.is_disabled(),
            "{verb:?} is offered on a read-only project"
        );
    }
}

/// The top of the field `name` labels, less the bottom of the one `above`
/// labels: the air between two rows whose first lines are those fields.
fn gap_between_fields(output: &egui::FullOutput, above: MessageId, name: MessageId) -> f32 {
    let field = |id| {
        node_rect(
            field_node(output, &messages().text(id)).unwrap_or_else(|| panic!("{id:?} field")),
        )
    };
    field(name).top() - field(above).bottom()
}

/// A refused entry is stated under its own field and holds Save, which would
/// otherwise drop it; fixing it lets the save through. Without a refusal
/// there is no line: the list ends at its field, an ordinary row gap above
/// the next row.
#[test]
fn a_refused_entry_is_stated_under_its_field_and_holds_save() {
    let mut app = veriloga_view_holding(TWO_MODULES);
    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    let ctx = themed_context();
    frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    let output = frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    let (include, defines) = (
        MessageId::VerilogABuildSettingsIncludePaths,
        MessageId::VerilogABuildSettingsDefines,
    );
    // Two lists with nothing refused stand the ordinary row gap apart.
    let ordinary = gap_between_fields(&output, defines, MessageId::VerilogABuildSettingsUndefines);
    assert!(ordinary > 0.0, "rows stand apart: {ordinary}");
    assert!(
        (gap_between_fields(&output, include, defines) - ordinary).abs() < 0.5,
        "with nothing refused, a list is followed by the ordinary row gap of {ordinary}"
    );

    // Any folder is an include folder; one listed already is refused.
    draft(&mut app).preprocessing.include_paths = vec!["../outside".to_owned()];
    draft(&mut app).preprocessing.include_draft = "../outside".to_owned();
    frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    let output = frame_with(&ctx, &mut app, DESKTOP, Vec::new());

    let refusal = messages().format(
        MessageId::VerilogABuildSettingsIncludeTwice,
        &[("path", "../outside")],
    );
    let line = output
        .platform_output
        .accesskit_update
        .as_ref()
        .and_then(|update| {
            update
                .nodes
                .iter()
                .map(|(_, node)| node)
                .find(|node| node.value() == Some(refusal.as_str()) && node.bounds().is_some())
        })
        .expect("the refusal is stated");
    let field = field_node(
        &output,
        &messages().text(MessageId::VerilogABuildSettingsIncludePaths),
    )
    .expect("the include path field");
    let (line, field) = (node_rect(line), node_rect(field));
    assert!(
        line.top() >= field.bottom() && line.top() - field.bottom() < 8.0,
        "under its field: line {line:?}, field {field:?}"
    );
    let next =
        node_rect(field_node(&output, &messages().text(defines)).expect("the defines field"));
    assert!(
        (next.top() - line.bottom() - ordinary).abs() < 0.5,
        "the line grows its row, and the next row keeps the ordinary gap: \
         line {line:?}, next {next:?}"
    );
    assert!(
        node(
            &output,
            &messages().text(MessageId::VerilogABuildSettingsSave)
        )
        .is_some_and(egui::accesskit::Node::is_disabled)
    );
    assert_eq!(save(&mut app).expect_err("held"), refusal);

    draft(&mut app).preprocessing.include_draft = r"D:\shared\headers".to_owned();
    assert!(save(&mut app).unwrap());
    let selected = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    let profile = resolve_veriloga_build_profile(selected.bundle())
        .unwrap()
        .profile;
    assert_eq!(profile.include_paths, ["../outside", r"D:\shared\headers"]);
}

/// Save & compile saves the settings and compiles with them: a module whose
/// value only a define supplies fails without it and compiles with it.
#[test]
fn save_and_compile_compiles_with_the_new_settings() {
    let mut app = veriloga_view_holding(NEEDS_A_DEFINE);
    let ctx = themed_context();
    app.execute_command_key(SourceCommand::CompileVerilogA.key());
    frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    wait_for_compile(&ctx, &mut app);
    assert!(
        app.state
            .code
            .source_editing
            .veriloga
            .compiles
            .latest_receipt()
            .is_none(),
        "without the define the module does not compile"
    );
    assert!(
        !app.state
            .code
            .source_editing
            .veriloga
            .compiles
            .latest_failure()
            .is_none_or(|failure| failure.is_empty())
    );

    app.execute_command_key(SourceCommand::VerilogABuildSettings.key());
    draft(&mut app).preprocessing.define_draft = "GAIN_VALUE=2m".to_owned();
    click(
        &ctx,
        &mut app,
        &messages().text(MessageId::VerilogABuildSettingsPrimary),
    );
    assert!(
        app.state.code.veriloga_build_settings.is_none(),
        "the form closed: {:?}",
        app.state
            .code
            .veriloga_build_settings
            .as_ref()
            .map(|form| &form.error)
    );
    wait_for_compile(&ctx, &mut app);
    frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    wait_for_compile(&ctx, &mut app);

    let selected = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    let profile = resolve_veriloga_build_profile(selected.bundle())
        .unwrap()
        .profile;
    assert_eq!(
        profile
            .preprocessor
            .defines
            .get("GAIN_VALUE")
            .map(String::as_str),
        Some("2m")
    );
    let veriloga = &app.state.code.source_editing.veriloga;
    assert!(
        veriloga.compiles.latest_failure().is_none(),
        "{:?}",
        veriloga.compiles.latest_failure()
    );
    let receipt = veriloga
        .compiles
        .latest_receipt()
        .expect("the module compiled");
    assert!(
        selected.matches_token(
            app.state.model.workspace.content.project.id(),
            receipt.compilation.token()
        ),
        "with the settings just saved"
    );
}
