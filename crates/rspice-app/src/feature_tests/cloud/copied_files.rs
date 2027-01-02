//! A project in the cloud that reads files from other folders: they go along
//! once the person wants it, and nothing of them does before.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rspice_app_cloud::services::saves::test_cloud::ProjectFileRole;
use rspice_app_cloud::workbench::saves::{Ask, EachSave, OtherFiles};
use rspice_app_services::workbench::lifecycle::project_lifecycle::canonical_native_path;
use rspice_app_state::diagnostics::LogSeverity;
use rspice_app_state::simulation::files_read::{Beside, OwnFolders, files_beside, path_in_folder};
use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
use rspice_app_state::state::command_catalog::CommandKey;
use rspice_app_state::state::stimulus_library::definition::{StimulusFamily, StimulusKind};
use rspice_app_state::state::workspace::keep_bundle_in_file;
use rspice_app_state::state::{
    Cell, CellViewRef, Component, ComponentType, DesignNote, DesignNoteKind, Point, ProjectDeck,
    ProjectSourceBundle, ProjectSourceOwner, View, ViewType,
};
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_project::persistence::read_without_results;

use super::saved_projects::{read_projects, run, session};
use super::sent_projects::{Computer, sign_in};
use crate::workbench::RSpiceApp;

/// What the project reads from other folders, as it is there.
const ELSEWHERE: [(&str, &str); 14] = [
    ("models/two.lib", ".model two D (IS=1e-14)\n"),
    (
        "cards/load.inc",
        ".param rload=10k\n.include \"deeper/more.inc\"\n",
    ),
    ("cards/deeper/more.inc", ".param unused=1\n"),
    ("data/step.csv", "0 0\n1u 5\n"),
    ("data/noise.csv", "0 1\n1u 2\n"),
    ("data/edge.csv", "0 2\n1u 3\n"),
    ("data/part.csv", "0 3\n1u 4\n"),
    ("data/bias.txt", "* saved\n.nodeset V(out)=2.5\n"),
    (
        "verilog/rom.va",
        "`include \"size.vh\"\nmodule rom(p, n);\n  inout p, n;\n  electrical p, n;\n  \
         reg [7:0] held [0:`SIZE];\n  initial $readmemh(\"../away/verilog/rom.hex\", held);\n  \
         analog I(p, n) <+ V(p, n) / 1k;\nendmodule\n",
    ),
    ("verilog/size.vh", "`define SIZE 3\n"),
    ("verilog/rom.hex", "01 02 03 04\n"),
    (
        "decks/bench.cir",
        "* Bench\n.include parts/bench.inc\nV1 a 0 1\nR1 a 0 {r}\n.op\n.end\n",
    ),
    ("decks/parts/bench.inc", ".param r=1k\n"),
    ("decks/parts/unread.inc", ".param r=2k\n"),
];

/// A library in a folder of its own.
const LIBRARY: &str = "parts";

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join("away").join(name);
    std::fs::create_dir_all(path.parent().unwrap()).expect("the folder is made");
    std::fs::write(path, text).expect("it is written");
}

/// A sheet with a source that reads `file`.
fn sheet_with_source(file: &str) -> rspice_design::schematic::owned::Schematic {
    let mut sheet = rspice_design::schematic::owned::Schematic::default();
    let source = Component::new(1, ComponentType::VoltageSourcePwlFile, Point::origin())
        .with_name_value("V1", file);
    sheet.document_mut_for_test().components.push(source);
    sheet
}

/// Have the project name a file of each kind from another folder.
fn name_files_elsewhere(computer: &mut Computer) {
    let root = computer.root.clone();
    for (name, text) in ELSEWHERE {
        write(&root, name, text);
    }
    let away = root.join("away");
    let project = root.join("project");
    let state = &mut computer.app().state;
    (state.model.model_library_manager)
        .load_library_file(away.join("models/two.lib"), None)
        .expect("the model file reads");

    // The divider does not run without the card that is included.
    state.model.schematic.with_undo("Change", |schematic| {
        let document = schematic.document_mut_for_test();
        let resistor = (document.components.iter_mut().rev())
            .find(|part| part.kind == ComponentType::Resistor)
            .expect("the divider has resistors");
        resistor.value = "{rload}".to_owned();
        let note = DesignNote::new(
            900,
            Point::new(0, 600),
            DesignNoteKind::SpiceDirective,
            ".include \"../away/cards/load.inc\"",
        );
        document.design_notes.push(note.expect("a note"));
    });
    state.sync_active_schematic_to_workspace();

    let own = state.model.workspace.content.project.root_library.clone();
    state.model.create_library(LIBRARY).expect("a library");
    for (library, cell, kind) in [
        (own.as_str(), "spare", ViewType::Schematic),
        (own.as_str(), "rom", ViewType::VerilogA),
        (LIBRARY, "probe", ViewType::Schematic),
    ] {
        let name = match kind {
            ViewType::VerilogA => "veriloga",
            _ => "schematic",
        };
        let mut cell = Cell::new(cell);
        cell.add_view(View::new(name, kind));
        (state.model.library_manager.edit_library(library))
            .expect("the library")
            .add_cell(cell);
    }
    let mut spare = sheet_with_source("../away/data/step.csv");
    let mut noisy = Component::new(2, ComponentType::VoltageSourcePwlFile, Point::new(80, 0));
    noisy.params = "file=../away/data/noise.csv".to_owned();
    spare.document_mut_for_test().components.push(noisy);
    let content = &mut state.model.workspace.content;
    for (library, cell, sheet) in [
        (own.as_str(), "spare", spare),
        (LIBRARY, "probe", sheet_with_source("../away/data/part.csv")),
    ] {
        let key = CellViewRef::new(library, cell, "schematic").key();
        content.schematic_buffers.insert(key, sheet);
    }
    let owner = ProjectSourceOwner::cell_view(CellViewRef::new(&own, "rom", "veriloga"));
    let mut rom = ProjectSourceBundle::try_new(owner, "rom.va", ELSEWHERE[8].1, [], [])
        .expect("the source is made");
    let file = away.join("verilog/rom.va");
    keep_bundle_in_file(&mut rom, Some(&file), Some(&project)).expect("it is read from its file");
    (content.insert_project_source_bundle(rom)).expect("the source is held");
    let edge = (content.stimulus_library)
        .new_definition(StimulusFamily::PwlFile, StimulusKind::Voltage)
        .expect("a stimulus")
        .id();
    (content
        .stimulus_library
        .get_mut(edge)
        .expect("the stimulus"))
    .set_file_reference("../away/data/edge.csv");
    let bench = ProjectDeck::for_file(&away.join("decks/bench.cir"), Some(&project));
    content.decks.push(bench);
    (state.model)
        .move_library_to_folder(LIBRARY, &away.join(LIBRARY))
        .expect("the library gets a folder");

    let plan = (state.model.sim_setup.stable_analysis_plan_mut()).expect("a test");
    let (id, _) = (plan.insert(AnalysisKind::OperatingPoint)).expect("an operating point");
    plan.edit(id, |draft| {
        if let AnalysisDraft::OperatingPoint(point) = draft {
            point.bias_load = "../away/data/bias.txt".to_owned();
        }
    })
    .expect("it reads a bias point");
    computer.save();
}

/// What the saved project in `file` reads besides itself.
fn read_by(file: &Path) -> Beside {
    let bytes = std::fs::read(file).expect("the project file is read");
    let project = read_without_results(&bytes, file, &BTreeMap::new()).expect("it is a project");
    files_beside(&project, file, &OwnFolders::default())
}

/// The names of files that are all in `folder`.
fn names_in(folder: &Path, files: &Beside) -> Vec<String> {
    let names = files.files.iter().map(|file| {
        let way = path_in_folder(folder, file);
        let way = way.unwrap_or_else(|| panic!("{file:?} is elsewhere"));
        way.rsplit('/').next().unwrap_or_default().to_owned()
    });
    names.collect::<BTreeSet<_>>().into_iter().collect()
}

/// The texts in the folder `away`, each by its way there.
fn away(computer: &Computer) -> BTreeMap<String, String> {
    fn all(folder: &Path, files: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(folder).expect("the folder is read") {
            let path = entry.expect("the folder is read").path();
            if path.is_dir() {
                all(&path, files);
            } else {
                let text = std::fs::read_to_string(&path).expect("it is a text");
                files.insert(path.display().to_string(), text);
            }
        }
    }
    let mut files = BTreeMap::new();
    all(&computer.root.join("away"), &mut files);
    files
}

fn save_to_cloud(other_files: Option<OtherFiles>) -> Ask {
    Ask::SaveToCloud {
        name: "Divider".to_owned(),
        each_save: EachSave::WithResults,
        other_files,
    }
}

fn step(computer: &mut Computer, step: CommandKey) {
    computer.app().execute_command_key(step);
    computer.frames(2);
}

/// A file of each kind that a project can read goes along, and another
/// computer, which has only the project's folder, runs it.
#[test]
fn everything_from_other_folders_goes_along_as_copies() {
    let mut computer = Computer::new();
    name_files_elsewhere(&mut computer);
    let originals = away(&computer);
    let before = read_by(&computer.file());
    computer.app().state.cloud.saves.save_to_cloud = true;
    computer.until("its files are listed", |computer| {
        computer.here().elsewhere.is_some()
    });
    let listed = computer.here().elsewhere.clone().expect("files elsewhere");
    let mut names: Vec<&str> = (ELSEWHERE.iter())
        .filter_map(|(name, _)| name.rsplit('/').next())
        .filter(|name| *name != "unread.inc")
        .chain([LIBRARY])
        .collect();
    names.sort_unstable();
    assert_eq!(listed.names, names);
    assert!(listed.sizes.with_results > computer.here().sizes.unwrap().with_results);

    computer.ask(save_to_cloud(Some(OtherFiles::Copy)));
    computer.until("it is in the cloud", |computer| {
        computer.cloud_of_file().is_some() && computer.is_done(1)
    });
    assert_eq!(computer.in_cloud().without, Vec::<String>::new());
    assert_eq!(computer.version(1), computer.saved());
    assert_eq!(away(&computer), originals);
    let copies = read_by(&computer.file());
    names_in(&computer.root.join("project"), &copies);

    // One step of Undo has the project read the originals again.
    let copied = format!("copy {} files into the project", names.len());
    let undone = (computer.app().state.model).project_step_description(true);
    assert_eq!(undone, Some(copied.as_str()));
    step(&mut computer, ids::UNDO);
    computer.ask(Ask::EachSave(EachSave::StaysHere));
    computer.save();
    assert_eq!(read_by(&computer.file()).files, before.files);
    step(&mut computer, ids::REDO);
    computer.save();
    assert_eq!(read_by(&computer.file()).files, copies.files);

    let file = open_elsewhere(&mut computer);
    let there = read_by(&file);
    assert_eq!(there.held, Default::default());
    let folder = file.parent().expect("a folder");
    // The model file and the library are in the project file now.
    let mut expected: Vec<&str> = (names.iter().copied())
        .filter(|name| !["two.lib", LIBRARY].contains(name))
        .chain(["diode.lib"])
        .collect();
    expected.sort_unstable();
    assert_eq!(names_in(folder, &there), expected);
    let model = &computer.replay.app.state.model;
    let cards = model
        .run_reference_model_cards()
        .expect("the models are read");
    assert!(cards.join("\n").to_lowercase().contains(".model two"));
    assert!(model.library_manager.get_library(LIBRARY).is_some());
    run(&mut computer.replay);
}

/// The model file `drive.lib` drives two nodes from the data that `first` and
/// `second` name, which are on the sheet with a load each.
fn link_drive(computer: &mut Computer, file: &Path, first: &str, second: &str) {
    let text = format!(
        ".subckt drive a b\nV1 a 0 PWL file={first}\nV2 b 0 PWL FILE \"{second}\"\n.ends\n"
    );
    std::fs::write(file, text).expect("it is written");
    let app = computer.app();
    app.symbol_library = rspice_app_design::schematic::symbols::SymbolLibrary::load_embedded().ok();
    let state = &mut app.state;
    (state.model.model_library_manager)
        .load_library_file(file, None)
        .expect("the model file reads");
    state.model.schematic.with_undo("Change", |schematic| {
        let cards = "XDRIVE one two drive\nRONE one 0 1k\nRTWO two 0 1k";
        let kind = DesignNoteKind::SpiceDirective;
        let note = DesignNote::new(900, Point::new(0, 600), kind, cards).expect("a note");
        schematic.document_mut_for_test().design_notes.push(note);
    });
    state.sync_active_schematic_to_workspace();
    computer.save();
}

/// What the newest run has at the two nodes.
fn driven(computer: &Computer) -> [Option<f64>; 2] {
    let newest = &computer.replay.app.state.model.simulation.retained.runs[0];
    ["V(one)", "V(two)"].map(|name| {
        let mut waves = newest.analyses.iter().flat_map(|of| &of.waveforms);
        let wave = waves.find(|wave| wave.name.eq_ignore_ascii_case(name));
        wave.and_then(|wave| wave.y.samples(..).last())
    })
}

/// The project as another computer opens it that has nothing else of it.
fn open_elsewhere(computer: &mut Computer) -> PathBuf {
    std::fs::remove_dir_all(computer.root.join("away")).expect("the originals go");
    std::fs::remove_dir_all(computer.root.join("project")).expect("the project goes");
    let other = computer.root.join("other");
    let mut app = RSpiceApp::test_instance();
    sign_in(&mut app, &computer.cloud, &other);
    let project = computer.id();
    computer.replay = session(app);
    read_projects(&mut computer.replay);
    computer.ask(Ask::Open {
        project,
        folder: Some(other),
    });
    computer.until("it is open", |computer| {
        canonical_native_path(&computer.replay.app.state.platform).is_some()
    });
    canonical_native_path(&computer.replay.app.state.platform).expect("a file")
}

/// The data that a linked model file names goes along with it, and a name
/// that two files would have stands for the same data as before.
#[test]
fn a_copied_model_file_takes_its_data_along() {
    let mut computer = Computer::new();
    write(&computer.root, "data/step.csv", "0 3\n1u 3\n");
    write(&computer.root, "more/step.csv", "0 4\n1u 4\n");
    let file = computer.root.join("away/drive.lib");
    link_drive(
        &mut computer,
        &file,
        "data/step.csv",
        "../away/more/step.csv",
    );
    let before = read_by(&computer.file());

    computer.ask(save_to_cloud(Some(OtherFiles::Copy)));
    computer.until("it is in the cloud", |computer| {
        computer.cloud_of_file().is_some() && computer.is_done(1)
    });
    assert_eq!(computer.in_cloud().without, Vec::<String>::new());
    let copies = read_by(&computer.file());
    step(&mut computer, ids::UNDO);
    computer.ask(Ask::EachSave(EachSave::StaysHere));
    computer.save();
    assert_eq!(read_by(&computer.file()).held, before.held);
    step(&mut computer, ids::REDO);
    computer.save();
    assert_eq!(read_by(&computer.file()).files, copies.files);
    run(&mut computer.replay);
    let here = driven(&computer);
    assert_eq!(here, [Some(3.0), Some(4.0)]);

    let file = open_elsewhere(&mut computer);
    let names = names_in(file.parent().expect("a folder"), &read_by(&file));
    assert_eq!(names, ["diode.lib", "step.csv"]);
    run(&mut computer.replay);
    assert_eq!(driven(&computer), here);
}

/// The data of a model file in the project's folder goes along, whether the
/// file is linked or the project holds it itself.
#[test]
fn data_in_the_folder_of_the_project_goes_along_with_its_model_file() {
    let mut computer = Computer::new();
    let folder = computer.root.join("project");
    for name in ["one.csv", "two.csv"] {
        std::fs::write(folder.join(name), "0 1\n1u 1\n").expect("it is written");
    }
    link_drive(
        &mut computer,
        &folder.join("drive.lib"),
        "one.csv",
        "two.csv",
    );
    let names = names_in(&folder, &read_by(&computer.file()));
    assert_eq!(names, ["diode.lib", "drive.lib", "one.csv", "two.csv"]);

    (computer.app().state.model)
        .copy_model_file_into_project("drive")
        .expect("the project takes it");
    computer.save();
    let names = names_in(&folder, &read_by(&computer.file()));
    assert_eq!(names, ["diode.lib", "one.csv", "two.csv"]);
}

/// A model file that the project holds keeps its text, so data that it names in
/// another folder is not copied, and the window says so.
#[test]
fn data_of_a_model_file_in_the_project_is_not_left_behind_unsaid() {
    let mut computer = Computer::new();
    write(&computer.root, "step.csv", "0 3\n1u 3\n");
    let file = computer.root.join("away/drive.lib");
    let name = "../away/step.csv";
    link_drive(&mut computer, &file, name, name);
    (computer.app().state.model)
        .copy_model_file_into_project("drive")
        .expect("the project takes it");
    computer.save();
    computer.ask(save_to_cloud(Some(OtherFiles::Copy)));
    computer.until("the window says why", |computer| failed(computer).is_some());
    assert_eq!(
        failed(&computer).as_deref(),
        Some(
            "“step.csv” could not be copied: the project holds the model file “drive”, which \
             names it in another folder."
        )
    );
    assert!(!computer.root.join("project/step.csv").exists());
}

/// Why the window says that the project did not go.
fn failed(computer: &Computer) -> Option<String> {
    let asked = computer.replay.app.cloud.saves.facts.asked.as_ref();
    asked.and_then(|asked| asked.failed.clone())
}

/// A project whose files were not looked at yet goes to the cloud without
/// them, and nothing of them is sent. Once the person wants copies, each Save
/// makes them.
#[test]
fn nothing_of_another_folder_is_sent_before_the_person_wants_it() {
    let mut computer = Computer::new();
    let card = |name: &str| format!(".model {name} D (IS=1e-14)\n");
    let link = |computer: &mut Computer, name: &str| {
        write(&computer.root, &format!("{name}.lib"), &card(name));
        let file = computer.root.join("away").join(format!("{name}.lib"));
        (computer.app().state.model.model_library_manager)
            .load_library_file(&file, None)
            .expect("the model file reads");
        computer.save();
    };
    link(&mut computer, "secret");
    // The project file keeps the text of a model file in base64.
    let holds = |bytes: &[u8], name: &str| {
        let bytes = String::from_utf8_lossy(bytes);
        bytes.contains(&format!(".model {name} D")) || bytes.contains(&STANDARD.encode(card(name)))
    };
    assert!(holds(&computer.saved(), "secret"), "the file here has it");
    computer.ask(save_to_cloud(None));
    computer.until("it is in the cloud", |computer| {
        computer.cloud_of_file().is_some() && computer.is_done(1)
    });
    assert_eq!(computer.in_cloud().without, ["secret.lib"]);
    for (_, name, bytes) in computer.cloud.files(computer.id(), 1) {
        assert!(!holds(&bytes, "secret"), "{name}");
    }

    computer.ask(Ask::OtherFiles(OtherFiles::Copy));
    computer.until("it is there with its copy", |computer| computer.is_done(2));
    assert_eq!(computer.in_cloud().without, Vec::<String>::new());
    assert!(holds(&computer.version(2), "secret"));
    assert_eq!(computer.version(2), computer.saved());
    computer.frames(5);
    assert!(computer.replay.app.cloud.saves.facts.asked.is_none());

    link(&mut computer, "later");
    computer.until("the next one is copied too", |computer| computer.is_done(3));
    assert!(holds(&computer.version(3), "later"));
    let said = "Copied later.lib into the project.";
    let log = &computer.replay.app.state.model.log_buffer;
    assert!(
        (log.entries())
            .any(|entry| { entry.severity == LogSeverity::Info && entry.message == said })
    );
    let text = std::fs::read_to_string(computer.root.join("away/later.lib")).unwrap();
    assert_eq!(text, card("later"));

    // Who leaves the files here is not asked again.
    computer.ask(Ask::OtherFiles(OtherFiles::Leave));
    link(&mut computer, "left");
    computer.until("the Save is there", |computer| computer.is_done(4));
    assert!(!holds(&computer.version(4), "left"));
    assert_eq!(computer.in_cloud().without, Vec::<String>::new());
}

/// When one file cannot be copied, the project is as it was, here and in the
/// cloud, and the window says why. It works once the file can be read.
#[test]
fn a_project_stays_as_it_is_when_a_copy_fails() {
    let mut computer = Computer::new();
    write(&computer.root, "open.cir", "* Free\n.end\n");
    write(&computer.root, "held.cir", "* Held\n.end\n");
    let (away, project) = (computer.root.join("away"), computer.root.join("project"));
    let decks = &mut computer.app().state.model.workspace.content.decks;
    for name in ["open.cir", "held.cir"] {
        decks.push(ProjectDeck::for_file(&away.join(name), Some(&project)));
    }
    computer.save();
    let saved = computer.saved();

    let held = Held::new(&away.join("held.cir"));
    computer.ask(save_to_cloud(Some(OtherFiles::Copy)));
    computer.until("the window says why", |computer| failed(computer).is_some());
    let said = failed(&computer).unwrap_or_default();
    assert!(
        said.starts_with("“held.cir” could not be copied: "),
        "{said}"
    );
    computer.frames(5);
    assert_eq!(computer.cloud_of_file(), None);
    assert_eq!(computer.cloud.used(), 0);
    assert_eq!(computer.saved(), saved);
    assert!(!project.join("open.cir").exists() && !project.join("held.cir").exists());
    assert!(computer.is_saved());

    drop(held);
    computer.ask(save_to_cloud(Some(OtherFiles::Copy)));
    computer.until("it is in the cloud", |computer| {
        computer.cloud_of_file().is_some() && computer.is_done(1)
    });
    let files = computer.cloud.files(computer.id(), 1);
    let linked = (files.iter()).filter(|(role, ..)| *role == ProjectFileRole::Linked);
    let linked: Vec<_> = linked.map(|(_, name, _)| name.as_str()).collect();
    assert_eq!(linked, ["held.cir", "models/diode.lib", "open.cir"]);
}

/// A file that nobody can read for a while.
struct Held {
    #[cfg(windows)]
    _file: std::fs::File,
    #[cfg(unix)]
    path: std::path::PathBuf,
}

impl Held {
    #[cfg(windows)]
    fn new(path: &Path) -> Self {
        use std::os::windows::fs::OpenOptionsExt as _;
        let mut options = std::fs::OpenOptions::new();
        let file = options.read(true).share_mode(0).open(path);
        Self {
            _file: file.expect("nobody else reads it"),
        }
    }

    #[cfg(unix)]
    fn new(path: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).expect("it is held");
        Self {
            path: path.to_path_buf(),
        }
    }
}

#[cfg(unix)]
impl Drop for Held {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let readable = std::fs::Permissions::from_mode(0o644);
        std::fs::set_permissions(&self.path, readable).expect("it can be read again");
    }
}
