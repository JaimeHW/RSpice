//! Add model file…: a vendor op-amp file and a Verilog-A file picked
//! together are read onto one sheet, and Add brings both into the project,
//! the op-amp's subcircuits into the model catalogue and the Verilog-A
//! module as a cell of the library the sheet chose, with no second dialog.

use rspice_ui_kit::raster::HeadlessContext as _;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use egui::{Context, Key, Pos2, Rect, vec2};

use crate::feature_tests::replay::{Replay, only};
use crate::workbench::RSpiceApp;
use egui::accesskit::Role;
use rspice_app_models::workbench::models::ModelsFeature;
use rspice_app_models::workbench::models::commands::ModelsCommand;
use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};
use rspice_app_state::state::model_library::ModelLibrary;
use rspice_app_state::state::model_library::file_reading::HandedModelFiles;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_state::state::workspace::WhenTaken;
use rspice_app_state::workbench::workspace::Workspace;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_workbench::workbench::framework::requests::VerilogAFileToImport;

const OPAMP: &str = "* Vendor op-amp macromodels\n\
.subckt OPA_FAST INP INN VCC VEE OUT\n\
RIN INP INN 10MEG\n\
E1 N1 0 INP INN 100k\n\
R1 N1 OUT 75\n\
.ends OPA_FAST\n\
.subckt OPA_SEALED INP INN VCC VEE OUT\n\
.prot\n\
Zk3Qw8Ur1Ty6Op4As9Df2Gh7Jk5Lz0Xc\n\
.unprot\n\
.ends OPA_SEALED\n\
.model DCLAMP D (IS=1e-14 N=1.05)\n";

const GAIN_STAGE: &str = "`include \"disciplines.vams\"\n\
module gain_stage(inp, out);\n\
inout inp, out; electrical inp, out;\n\
parameter real gain = 10;\n\
analog V(out) <+ gain * V(inp);\n\
endmodule\n";

fn folder(label: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!(
        "rspice-add-model-file-{label}-{}-{}",
        std::process::id(),
        rspice_app_state::time_compat::unix_epoch().as_nanos()
    ));
    std::fs::create_dir_all(&folder).expect("the fixture folder is made");
    folder
}

fn write(folder: &Path, name: &str, text: &str) -> PathBuf {
    let path = folder.join(name);
    std::fs::write(&path, text).expect("the fixture file is written");
    path
}

fn frame(ctx: &Context, app: &mut RSpiceApp, events: Vec<egui::Event>) {
    let _ = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 900.0))),
            events,
            ..Default::default()
        },
        |ui| {
            let ctx = ui.ctx().clone();
            app.prepare_frame(&ctx);
            app.render_frame_chrome(ui);
            app.render_frame_dialogs(&ctx);
        },
    );
}

fn enter() -> egui::Event {
    egui::Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_op_amp_file_and_a_veriloga_file_join_the_project_through_one_sheet() {
    let folder = folder("one-sheet");
    let opamp = write(&folder, "opa_vendor.lib", OPAMP);
    let gain = write(&folder, "gain_stage.va", GAIN_STAGE);
    let ctx = Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Models);
    script_next_choice(ScriptedChoice::ChoseSeveral(vec![opamp, gain]));

    app.execute_command_key(ModelsCommand::AddModelFile.key());
    let mut waited = 0;
    loop {
        frame(&ctx, &mut app, Vec::new());
        if app.state.models.model_files.is_read() {
            break;
        }
        waited += 1;
        assert!(waited < 600, "the files were never read");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        app.state
            .model
            .model_library_manager
            .get_library("opa_vendor")
            .is_none(),
        "nothing joins the project before Add"
    );

    frame(&ctx, &mut app, vec![enter()]);
    frame(&ctx, &mut app, Vec::new());
    std::fs::remove_dir_all(&folder).ok();

    assert!(
        !app.state.models.model_files.is_open(),
        "Add closed the sheet"
    );
    let library = app
        .state
        .model
        .model_library_manager
        .get_library("opa_vendor")
        .expect("the op-amp file joined the project");
    assert!(library.subcircuits.contains_key("OPA_FAST"));
    assert!(
        !library.subcircuits.contains_key("OPA_SEALED"),
        "an encrypted subcircuit is never read"
    );
    assert!(
        app.state.code.source_editing.veriloga.import_form.is_none(),
        "the Verilog-A file opened no second dialog"
    );
    let made = app
        .state
        .model
        .library_manager
        .libraries_sorted()
        .into_iter()
        .find_map(|library| library.get_cell("gain_stage"))
        .and_then(|cell| cell.get_view("veriloga"))
        .map(|view| view.view_type);
    assert_eq!(
        made,
        Some(rspice_app_state::state::ViewType::VerilogA),
        "the Verilog-A module became a cell"
    );
    let said = app
        .state
        .workbench
        .prompt
        .as_ref()
        .map(|prompt| prompt.text.clone())
        .unwrap_or_default();
    assert!(
        said.starts_with("Added opa_vendor.lib. Imported gain_stage.va as "),
        "the status line says what was added and made: {said}"
    );
    let logged = app
        .state
        .model
        .log_buffer
        .entries()
        .map(|entry| entry.message.clone())
        .collect::<Vec<_>>();
    assert!(
        logged.iter().any(|line| {
            line.starts_with("A run passes over OPA_SEALED at opa_vendor.lib:")
                && line.contains("encrypted")
        }),
        "the Console says where the sealed subcircuit is and why a run passes over it: \
         {logged:?}"
    );
}

fn on_models() -> Replay {
    let mut replay = Replay::new();
    replay.app.state.workbench.activate(Workspace::Models);
    replay.frame(Vec::new());
    replay
}

/// Frames until the sheet lists what was read.
fn wait_until_read(replay: &mut Replay) {
    for _ in 0..600 {
        replay.frame(Vec::new());
        if replay.app.state.models.model_files.is_read() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("the files were never read");
}

/// The library `name` of the project, which keeps its own copy of every file
/// it reads.
fn kept<'a>(replay: &'a Replay, name: &str) -> &'a ModelLibrary {
    let library = replay
        .app
        .state
        .model
        .model_library_manager
        .get_library(name)
        .unwrap_or_else(|| panic!("{name} joined the project"));
    assert!(library.source_authority.uses_retained_bytes());
    library
}

/// A browser's drop names no path and hands over one file a frame. A file
/// that includes another waits on the sheet, which cannot add it, until the
/// other is dropped on it too; then both join the project as one copy.
#[test]
fn a_file_dropped_on_the_sheet_joins_the_one_that_includes_it() {
    let mut replay = on_models();
    replay.drop_bytes(
        "opa.lib",
        b".include 'parts/stage.inc'\n.subckt OPA INP INN OUT\nX1 INP OUT STAGE\n.ends\n",
    );
    wait_until_read(&mut replay);
    replay.key(Key::Enter, egui::Modifiers::NONE);
    assert!(
        replay.app.state.models.model_files.is_open(),
        "there is nothing to add yet"
    );

    replay.drop_bytes("stage.inc", b".subckt STAGE A B\nR1 A B 1k\n.ends\n");
    wait_until_read(&mut replay);
    replay.key(Key::Enter, egui::Modifiers::NONE);
    assert!(!replay.app.state.models.model_files.is_open());
    let library = kept(&replay, "opa");
    assert!(library.subcircuits.contains_key("OPA"));
    assert_eq!(library.source_contents.len(), 2, "both files are kept");
}

/// A file dropped on the Design canvas under a name only a model file has is
/// read for Add model file…, whichever of those names it is. Under one a deck
/// has too, it is not.
#[test]
fn a_model_file_dropped_on_the_canvas_is_known_by_its_name() {
    for (name, read) in [
        ("45nm_HP.pm", true),
        ("standard.DIO", true),
        ("notes.txt", false),
    ] {
        let mut replay = on_models();
        replay.app.state.open_project_session();
        replay.app.state.workbench.activate(Workspace::Design);
        replay.frames(Vec::new());
        replay.drop_bytes(name, b".model DX D(IS=1n)\n");
        replay.frames(Vec::new());
        let sheet = &replay.app.state.models.model_files;
        assert_eq!(sheet.is_open(), read, "{name}");
    }
}

/// Add these files, handed over together, through the sheet.
fn add_together(replay: &mut Replay, files: &[(&str, &str)]) {
    list_together(replay, files);
    replay.key(Key::Enter, egui::Modifiers::NONE);
}

/// List these files, handed over together, on the sheet.
fn list_together(replay: &mut Replay, files: &[(&str, &str)]) {
    let files = files
        .iter()
        .map(|(name, text)| ((*name).to_owned(), text.as_bytes().to_vec()));
    ModelsFeature::add_handed_files(
        &mut crate::workbench::features::cx(&mut replay.app),
        HandedModelFiles::picked(files.collect()),
    );
    wait_until_read(replay);
}

/// The project's model files, by name, in its order.
fn held(replay: &Replay) -> Vec<String> {
    let manager = &replay.app.state.model.model_library_manager;
    let mut files = manager.catalog().libraries().collect::<Vec<_>>();
    files.retain(|library| library.source_authority.uses_retained_bytes());
    files.iter().map(|library| library.name.clone()).collect()
}

/// The project names a model file by its name without the extension, and
/// another file of that name by its whole name, so two files picked together
/// under one such name are both added. The whole Add is one step of Undo.
#[test]
fn files_of_one_name_are_both_added_and_one_undo_takes_them_back() {
    let mut replay = on_models();
    replay.app.state.open_project_session();
    let before = held(&replay);
    let subcircuit = ".subckt OPA INP INN OUT\nR1 INP OUT 1k\n.ends\n";
    add_together(
        &mut replay,
        &[
            ("opa.lib", subcircuit),
            ("Opa.mod", ".model OPADIODE D(IS=1n)\n"),
        ],
    );
    assert!(kept(&replay, "opa").subcircuits.contains_key("OPA"));
    assert!(kept(&replay, "Opa.mod").models.contains_key("OPADIODE"));

    replay
        .app
        .state
        .undo_project_design()
        .expect("Undo succeeds")
        .expect("the Add is one step of the project's history");
    assert_eq!(held(&replay), before, "one Undo takes both files back");
}

/// Choose what becomes of the file `name` on the sheet, whose name the
/// project has already.
fn choose(replay: &mut Replay, name: &str, choice: &str) {
    let asks = format!("What becomes of {name}");
    replay.click(&asks, Role::ComboBox);
    replay.click(choice, Role::ListBoxOption);
}

/// Keep the files listed as `way` says: copied, or read where they are.
fn keep(replay: &mut Replay, way: &str) {
    replay.click("Keep files", Role::ComboBox);
    replay.click(way, Role::ListBoxOption);
}

/// Whether the sheet says `words` of a file.
fn says(replay: &mut Replay, words: &str) -> bool {
    let shown = replay.frames(Vec::new());
    shown.iter().any(|control| {
        [&control.label, &control.value]
            .into_iter()
            .any(|said| said.contains(words))
    })
}

/// A file called as one the project has asks on its row what becomes of the
/// two, and is left out until the engineer says. It can take the place of
/// the project's, under its name, and one Undo brings that back; or both are
/// kept.
#[test]
fn a_file_called_as_one_the_project_has_replaces_it_or_is_kept_beside_it() {
    let mut replay = on_models();
    replay.app.state.open_project_session();
    let mut names = held(&replay);
    let version = |value: &str| format!(".subckt OPA INP OUT\nR1 INP OUT {value}\n.ends\n");
    let holds = |replay: &Replay, name: &str, value: &str| {
        let text = kept(replay, name).source_contents[0].text();
        text.contains(value)
    };
    add_together(&mut replay, &[("opa.lib", &version("1k"))]);
    names.push("opa".to_owned());

    list_together(&mut replay, &[("opa.lib", &version("2k"))]);
    assert!(says(&mut replay, "The project already has opa.lib"));
    replay.key(Key::Enter, egui::Modifiers::NONE);
    assert!(
        replay.app.state.models.model_files.is_open(),
        "nothing is added until the engineer says so"
    );
    choose(&mut replay, "opa.lib", "Replace");
    assert!(says(&mut replay, "Takes the place of opa.lib"));
    replay.click("Add file", Role::Button);
    assert_eq!(held(&replay), names, "the project has one file of the name");
    assert!(holds(&replay, "opa", "2k"));
    let undone = replay.app.state.undo_project_design();
    undone
        .expect("Undo succeeds")
        .expect("it is one step of the project's history");
    assert!(holds(&replay, "opa", "1k"));

    list_together(&mut replay, &[("opa.lib", &version("2k"))]);
    choose(&mut replay, "opa.lib", "Keep both");
    replay.click("Add file", Role::Button);
    names.push("opa.lib-2".to_owned());
    assert_eq!(held(&replay), names);
    assert!(holds(&replay, "opa", "1k") && holds(&replay, "opa.lib-2", "2k"));

    let another = ".model OTHER D(IS=1n)\n";
    add_together(&mut replay, &[("opa.lib", another), ("other.lib", another)]);
    names.push("other".to_owned());
    assert_eq!(held(&replay), names, "the file left out is not added");
}

/// A stage of gain `GAIN`, whose header is shared by the models beside it.
#[cfg(not(target_arch = "wasm32"))]
fn stage(name: &str) -> String {
    format!(
        "`include \"disciplines.vams\"\n`include \"common.vams\"\n\
         module {name}(inp, out);\ninout inp, out; electrical inp, out;\n\
         analog V(out) <+ `GAIN * V(inp);\nendmodule\n"
    )
}

/// The sheet over `files`, read, in a project saved in the folder `project`.
#[cfg(not(target_arch = "wasm32"))]
fn sheet_of(files: &[PathBuf], project: &Path) -> Replay {
    let mut replay = on_models();
    let held = &mut replay.app.state.model.workspace.content.project;
    held.set_path(project.join("kit.rspiceproj"));
    script_next_choice(ScriptedChoice::ChoseSeveral(files.to_vec()));
    let command = ModelsCommand::AddModelFile.key();
    replay.app.execute_command_key(command);
    wait_until_read(&mut replay);
    replay
}

/// The file on disk each Verilog-A cell of the project reads, by cell.
#[cfg(not(target_arch = "wasm32"))]
fn veriloga_files(replay: &Replay) -> Vec<(String, PathBuf)> {
    use rspice_app_state::state::ProjectSourceOwner;
    let content = &replay.app.state.model.workspace.content;
    let mut files = content
        .project_sources
        .iter_bundles()
        .filter_map(|bundle| match bundle.owner() {
            ProjectSourceOwner::CellView { reference } => {
                Some((reference.cell.clone(), bundle.file()?.to_path_buf()))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    files.sort();
    files
}

/// Two Verilog-A files added together both become cells, though each one's
/// compile waits for the one before it, and the header they share is copied
/// into the project once.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn every_veriloga_file_of_one_add_becomes_a_cell() {
    let (vendor, project) = (folder("both"), folder("both-project"));
    write(&vendor, "common.vams", "`define GAIN 2\n");
    let files = ["first", "second"].map(|name| write(&vendor, &format!("{name}.va"), &stage(name)));
    let mut replay = sheet_of(&files, &project);

    replay.key(Key::Enter, egui::Modifiers::NONE);
    replay.frames(Vec::new());
    let made = ["first", "second"].map(|name| (name.to_owned(), format!("{name}.va").into()));
    assert_eq!(veriloga_files(&replay), made);
    for name in ["first.va", "second.va", "common.vams"] {
        assert!(project.join(name).is_file(), "{name} is copied");
    }
    for folder in [vendor, project] {
        std::fs::remove_dir_all(folder).ok();
    }
}

/// A Verilog-A file whose copy would meet another in the project folder asks
/// on its row what becomes of the two, before anything is added. The header
/// that would take the place of another with it is named there. Linked where
/// it is, it asks nothing.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_veriloga_file_the_project_folder_has_asks_on_its_row_what_becomes_of_it() {
    let (vendor, project) = (folder("taken"), folder("taken-project"));
    write(&vendor, "common.vams", "`define GAIN 2\n");
    let file = write(&vendor, "first.va", &stage("first"));
    let there = write(&project, "first.va", "// another model\n");
    let header = write(&project, "common.vams", "`define GAIN 1\n");
    let mut replay = sheet_of(std::slice::from_ref(&file), &project);

    assert!(says(&mut replay, "The project folder already has first.va"));
    replay.key(Key::Enter, egui::Modifiers::NONE);
    assert!(
        replay.app.state.models.model_files.is_open(),
        "there is nothing to add until the engineer says so"
    );
    choose(&mut replay, "first.va", "Keep both");
    assert!(says(&mut replay, "first.va.sources"));
    choose(&mut replay, "first.va", "Replace");
    assert!(says(&mut replay, "places of first.va and common.vams"));
    keep(&mut replay, "Link by path");
    assert!(!says(&mut replay, "What becomes of"), "a link asks nothing");
    keep(&mut replay, "Copy into project");
    let text = |at: &Path| std::fs::read_to_string(at).unwrap();
    assert_eq!(text(&there), "// another model\n", "nothing is written yet");
    replay.click("Add file", Role::Button);
    assert_eq!(text(&there), stage("first"));
    assert_eq!(text(&header), "`define GAIN 2\n");
    assert_eq!(
        veriloga_files(&replay),
        [("first".to_owned(), "first.va".into())]
    );
    for folder in [vendor, project] {
        std::fs::remove_dir_all(folder).ok();
    }
}

/// Bring the Verilog-A file `file` into the project as the sheet does, where
/// `when_taken` says what becomes of it beside a file of its name and the
/// reader was `told_of` the files it takes the places of. What the notices
/// say of it.
#[cfg(not(target_arch = "wasm32"))]
fn bring_in(
    replay: &mut Replay,
    file: &Path,
    when_taken: WhenTaken,
    told_of: &[PathBuf],
) -> String {
    let content = &replay.app.state.model.workspace.content;
    let library = content.project.root_library.clone();
    replay.app.state.workbench.toasts = Default::default();
    replay.app.import_veriloga_files(vec![VerilogAFileToImport {
        path: file.to_path_buf(),
        library,
        copy: true,
        when_taken,
        told_of: told_of.to_vec(),
        handed_sources: Vec::new(),
    }]);
    let said = crate::feature_tests::code::notices_said(&mut replay.app);
    said.into_iter().map(|(_, why)| why).collect()
}

/// A project saved in the folder `project`, open.
#[cfg(not(target_arch = "wasm32"))]
fn saved_in(project: &Path) -> Replay {
    let mut replay = on_models();
    replay.app.state.open_project_session();
    let held = &mut replay.app.state.model.workspace.content.project;
    held.set_path(project.join("kit.rspiceproj"));
    replay
}

/// The texts every source of the project holds, each once.
#[cfg(not(target_arch = "wasm32"))]
fn texts_read(replay: &Replay) -> BTreeSet<String> {
    let content = &replay.app.state.model.workspace.content;
    let sources = content.project_sources.iter_bundles();
    sources
        .flat_map(|source| source.disk_files().map(|(_, text)| text.to_owned()))
        .collect()
}

/// A Verilog-A file that takes the place of the project's own is read by the
/// cells of that one, and the header it brings by every cell that includes
/// it. One Undo puts the old bytes back on disk and Redo the new ones. No
/// file is written over that the reader was not told of, that is being
/// edited, or that another program changed since.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_veriloga_file_that_takes_the_place_of_the_projects_own_is_one_step() {
    let (old, new) = (folder("over-old"), folder("over-new"));
    let project = folder("over-project");
    write(&old, "common.vams", "`define GAIN 2\n");
    write(&new, "common.vams", "`define GAIN 3\n");
    let next = format!(
        "// The next version\n{}module spare(a); inout a; electrical a; endmodule\n",
        stage("first")
    );
    let file = write(&new, "first.va", &next);
    let mut replay = saved_in(&project);
    for name in ["first", "other"] {
        let file = write(&old, &format!("{name}.va"), &stage(name));
        assert_eq!(bring_in(&mut replay, &file, WhenTaken::Skip, &[]), "");
    }
    let names = ["first.va", "common.vams"];
    let there = names.map(|name| project.join(name));
    let on_disk = || there.clone().map(|at| std::fs::read_to_string(at).unwrap());
    let cells = |replay: &Replay| {
        let state = &replay.app.state.model;
        let library = &state.workspace.content.project.root_library;
        let library = state.library_manager.get_library(library).unwrap();
        ["first", "first_va", "other", "spare"].map(|cell| library.get_cell(cell).is_some())
    };
    let (before, after) = (
        [stage("first"), "`define GAIN 2\n".to_owned()],
        [next.clone(), "`define GAIN 3\n".to_owned()],
    );
    let read_before = texts_read(&replay);
    assert_eq!(
        (on_disk(), cells(&replay)),
        (before.clone(), [true, false, true, false])
    );

    let said = bring_in(&mut replay, &file, WhenTaken::Skip, &[]);
    assert!(said.contains("already has first.va"), "{said}");
    let said = bring_in(&mut replay, &file, WhenTaken::Replace, &there[..1]);
    assert!(said.contains("another common.vams now"), "{said}");
    assert_eq!(on_disk(), before, "a file not told of is not written over");

    assert_eq!(bring_in(&mut replay, &file, WhenTaken::Replace, &there), "");
    assert_eq!(on_disk(), after);
    assert_eq!(cells(&replay), [true, false, true, true]);
    let read_after = BTreeSet::from([next, stage("other"), "`define GAIN 3\n".to_owned()]);
    assert_eq!(texts_read(&replay), read_after);

    let undone = replay.app.state.undo_project_design();
    undone.expect("Undo succeeds").expect("it is one step");
    assert_eq!(
        (on_disk(), cells(&replay)),
        (before.clone(), [true, false, true, false])
    );
    assert_eq!(texts_read(&replay), read_before);
    let redone = replay.app.state.redo_project_design();
    redone.expect("Redo succeeds").expect("it is one step");
    assert_eq!(
        (on_disk(), texts_read(&replay)),
        (after.clone(), read_after)
    );
    std::fs::write(&there[1], "`define GAIN 4\n").unwrap();
    assert!(replay.app.state.undo_project_design().is_err());
    assert_eq!(
        on_disk()[0],
        after[0],
        "no file is written when one changed"
    );
    std::fs::write(&there[1], &after[1]).unwrap();
    let undone = replay.app.state.undo_project_design();
    undone.expect("Undo succeeds").expect("it is one step");

    let content = &mut replay.app.state.model.workspace.content;
    let edited = content
        .project_sources
        .iter_bundles()
        .find(|source| source.file() == Some(Path::new("first.va")))
        .map(|source| (source.id(), source.root().logical_path().to_owned()))
        .expect("the project keeps first.va");
    content
        .replace_project_source_bundle_file(edited.0, &edited.1, "// an edit\n".to_owned())
        .expect("the source is edited");
    let said = bring_in(&mut replay, &file, WhenTaken::Replace, &there);
    assert!(said.contains("not saved"), "{said}");
    assert_eq!(on_disk(), before, "a file being edited is not written over");
    for folder in [old, new, project] {
        std::fs::remove_dir_all(folder).ok();
    }
}

/// A Verilog-A file kept beside the project's own of its name takes a free
/// name there, or a folder of its own where a header it includes is another
/// one, and gets a cell of its own.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_veriloga_file_kept_beside_the_projects_own_has_a_free_name() {
    let (vendor, project) = (folder("beside"), folder("beside-project"));
    write(&vendor, "common.vams", "`define GAIN 2\n");
    let file = write(&vendor, "first.va", &stage("first"));
    let mut replay = saved_in(&project);
    for gain in [2, 2, 3] {
        write(&vendor, "common.vams", &format!("`define GAIN {gain}\n"));
        assert_eq!(bring_in(&mut replay, &file, WhenTaken::KeepBoth, &[]), "");
    }
    let kept = [
        ("first", "first.va"),
        ("first_va", "first_2.va"),
        ("first_va2", "first.va.sources/first.va"),
    ];
    let kept = kept.map(|(cell, file)| (cell.to_owned(), PathBuf::from(file)));
    assert_eq!(veriloga_files(&replay), kept);
    for folder in [vendor, project] {
        std::fs::remove_dir_all(folder).ok();
    }
}

/// A file Add could not bring in after all is named in a notice with why,
/// beside what was added.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_file_add_could_not_bring_in_is_named_in_a_notice() {
    let (vendor, project) = (folder("gone"), folder("gone-project"));
    write(&vendor, "common.vams", "`define GAIN 2\n");
    let files = ["first", "second"].map(|name| write(&vendor, &format!("{name}.va"), &stage(name)));
    let mut replay = sheet_of(&files, &project);
    std::fs::remove_file(&files[0]).unwrap();

    replay.key(Key::Enter, egui::Modifiers::NONE);
    replay.frames(Vec::new());
    assert_eq!(
        veriloga_files(&replay),
        [("second".to_owned(), "second.va".into())]
    );
    let said = crate::feature_tests::code::notices_said(&mut replay.app);
    assert!(
        said.iter()
            .any(|(title, why)| title == "Model file not added"
                && why.starts_with("first.va was not added: ")),
        "{said:?}"
    );
    for folder in [vendor, project] {
        std::fs::remove_dir_all(folder).ok();
    }
}

/// The files of a folder a browser hands over: the engineer ticks the model
/// files to add with a press on each one's row, and each comes with the
/// files it includes.
#[test]
fn the_model_files_ticked_in_a_folder_join_the_project() {
    let mut replay = on_models();
    let file = |name: &str, text: &str| (name.to_owned(), text.as_bytes().to_vec());
    ModelsFeature::add_handed_files(
        &mut crate::workbench::features::cx(&mut replay.app),
        HandedModelFiles::folder(vec![
            file("README.md", "A kit."),
            file("design.lib", ".param fnoicor = 0\n"),
            file("kit.lib", ".include 'parts/fet.inc'\n"),
            file("parts/fet.inc", ".model NFET NMOS (LEVEL=1)\n"),
        ]),
    );
    let asked = replay.frames(Vec::new());
    assert!(
        !asked.iter().any(|control| control.label.contains("README")),
        "only model files are offered"
    );
    for name in ["design.lib", "kit.lib"] {
        let shown = replay.frames(Vec::new());
        let row = shown
            .iter()
            .find(|control| control.role == Role::CheckBox && control.label.contains(name))
            .unwrap_or_else(|| panic!("{name} is listed"))
            .center;
        replay.press_at(row);
    }
    let shown = replay.frames(Vec::new());
    let read = only(&shown, "Read", Role::Button).center;
    replay.press_at(read);
    wait_until_read(&mut replay);
    replay.key(Key::Enter, egui::Modifiers::NONE);
    assert_eq!(kept(&replay, "kit").source_contents.len(), 2);
    kept(&replay, "design");
    assert!(
        replay
            .app
            .state
            .model
            .model_library_manager
            .get_library("fet")
            .is_none(),
        "a file not ticked is no model file of the project"
    );
}
