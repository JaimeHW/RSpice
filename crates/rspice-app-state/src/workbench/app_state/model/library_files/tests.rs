//! Libraries kept in folders of their own, through the commands a page
//! calls: two projects in one process share one folder.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::state::{Cell, CellViewRef, View, ViewType};
use crate::workbench::app::schematic::edit_authority::ReadOnlyCause;
use crate::workbench::app_state::design_history::HistoryEffects;
use rspice_design::library::folder::encode_library_file;
use rspice_project::ProjectFile;

const LIBRARY: &str = "shared_parts";

/// A folder of its own under the system's temporary folder, removed when
/// the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "rspice-library-files-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An open project whose file is `project` (not yet written).
fn project(project: &Path) -> Model {
    let mut model = Model::session_start();
    model.workspace.content.project.path = Some(project.to_path_buf());
    model
}

/// `model` with the embedded library `shared_parts`: one amplifier with a
/// schematic and a symbol.
fn with_library(model: &mut Model) {
    model.create_library(LIBRARY).unwrap();
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    cell.add_view(View::new("symbol", ViewType::Symbol));
    model
        .library_manager
        .get_library_mut(LIBRARY)
        .unwrap()
        .add_cell(cell);
    model.workspace.content.schematic_buffers.insert(
        CellViewRef::new(LIBRARY, "amp", "schematic").key(),
        Default::default(),
    );
}

fn schematic_file() -> LibraryFile {
    LibraryFile::cell_view("amp", &View::new("schematic", ViewType::Schematic))
}

/// The project as its file holds it, but for the catalog's revision, which
/// only moves forward, through Undo too.
fn project_bytes(model: &Model) -> String {
    let file = working_file(model);
    let text = rspice_project::serialize_project_file(&file).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    value["libraries"]["revision"] = serde_json::Value::from(0);
    serde_json::to_string_pretty(&value).unwrap()
}

/// The open project as a file, without the simulation setup a session
/// starts with.
fn working_file(model: &Model) -> ProjectFile {
    let mut workspace = (*model.workspace.content).clone();
    workspace.simulation_plan_payloads.clear();
    ProjectFile::new(workspace, model.library_manager.clone())
}

/// Change what the amplifier's schematic view records, as an edit would.
fn annotate(model: &mut Model, note: &str) {
    model
        .library_manager
        .get_library_mut(LIBRARY)
        .unwrap()
        .cells
        .get_mut("amp")
        .unwrap()
        .views
        .get_mut("schematic")
        .unwrap()
        .metadata
        .insert("note".to_owned(), note.to_owned());
}

fn note(model: &Model) -> Option<String> {
    model.library_manager.get_library(LIBRARY)?.cells["amp"].views["schematic"]
        .metadata
        .get("note")
        .cloned()
}

fn step(model: &mut Model, forward: bool) {
    let staged = if forward {
        model.stage_project_redo()
    } else {
        model.stage_project_undo()
    }
    .unwrap()
    .expect("a step to take");
    let mut effects = HistoryEffects::default();
    let applied = model
        .apply_project_step(staged, None, &mut effects)
        .unwrap();
    model.finish_project_step(applied).unwrap();
}

/// The library `shared_parts` moved out of a first project into `folder`,
/// which then holds it Editable.
fn moved_out(scratch: &Scratch) -> (Model, PathBuf) {
    let folder = scratch.0.join("libraries").join(LIBRARY);
    let mut owner = project(&scratch.0.join("first").join("design.rspiceproj"));
    with_library(&mut owner);
    owner.move_library_to_folder(LIBRARY, &folder).unwrap();
    (owner, folder)
}

#[test]
fn moving_a_library_to_its_folder_writes_its_files_and_undo_puts_it_back_byte_for_byte() {
    let scratch = Scratch::new("move");
    let folder = scratch.0.join("libraries").join(LIBRARY);
    let mut model = project(&scratch.0.join("first").join("design.rspiceproj"));
    with_library(&mut model);
    let embedded = project_bytes(&model);

    model.move_library_to_folder(LIBRARY, &folder).unwrap();
    assert!(folder.join("library.rspicelib").is_file());
    assert!(folder.join("amp/schematic/schematic.json").is_file());
    let reference = model.library_manager.reference(LIBRARY).unwrap();
    assert_eq!(reference.path.as_str(), "../libraries/shared_parts");
    assert_eq!(reference.mode, LibraryMode::Editable);
    assert!(matches!(
        model.reference_status(LIBRARY),
        Some(ReferenceStatus::Found {
            mode: LibraryMode::Editable,
            moved_on: 0,
            ..
        })
    ));
    let moved = project_bytes(&model);
    assert!(!moved.contains("\"amp\""), "the cells are the folder's now");

    step(&mut model, false);
    assert_eq!(project_bytes(&model), embedded);
    assert_eq!(
        model.reference_status(LIBRARY),
        Some(ReferenceStatus::InProject)
    );
    step(&mut model, true);
    assert_eq!(project_bytes(&model), moved);
}

#[test]
fn attaching_a_library_reads_its_folder_and_undo_gives_back_the_project_byte_for_byte() {
    let scratch = Scratch::new("attach");
    let (_owner, folder) = moved_out(&scratch);
    let mut model = project(&scratch.0.join("second").join("design.rspiceproj"));
    let before = project_bytes(&model);

    let choice = model.library_path_choice(&folder).unwrap();
    assert_eq!(choice.stored.as_str(), "../libraries/shared_parts");
    assert_eq!(
        model.attach_library(&folder, choice.stored).unwrap(),
        LIBRARY
    );
    assert!(
        model
            .library_manager
            .get_library(LIBRARY)
            .unwrap()
            .read_only
    );
    assert!(
        model
            .workspace
            .content
            .schematic_buffers
            .contains_key(&CellViewRef::new(LIBRARY, "amp", "schematic").key())
    );
    assert_eq!(
        model.library_file_status(LIBRARY, &schematic_file()),
        Some(CellViewStatus::Found {
            revision: 1,
            saved_with: None
        })
    );
    let attached = project_bytes(&model);
    assert_ne!(attached, before);
    assert!(
        model
            .attach_library(
                &folder,
                LibraryPath::new("../libraries/shared_parts").unwrap()
            )
            .unwrap_err()
            .contains("already attached")
    );

    step(&mut model, false);
    assert_eq!(project_bytes(&model), before);
    assert_eq!(model.reference_status(LIBRARY), None);
    step(&mut model, true);
    assert_eq!(project_bytes(&model), attached);

    assert_eq!(model.detach_library(LIBRARY).unwrap(), Vec::<String>::new());
    assert_eq!(project_bytes(&model), before);
}

#[test]
fn two_projects_in_one_process_cannot_edit_one_cellview_at_once() {
    let scratch = Scratch::new("locks");
    let (mut first, folder) = moved_out(&scratch);
    let mut second = project(&scratch.0.join("second").join("design.rspiceproj"));
    let path = second.library_path_choice(&folder).unwrap().stored;
    second.attach_library(&folder, path).unwrap();
    assert!(
        second
            .claim_library_file(LIBRARY, &schematic_file())
            .unwrap_err()
            .contains("read-only")
    );
    second
        .set_library_mode(LIBRARY, LibraryMode::Editable)
        .unwrap();

    first
        .claim_library_file(LIBRARY, &schematic_file())
        .unwrap();
    first
        .claim_library_file(LIBRARY, &schematic_file())
        .unwrap();
    let refusal = second
        .claim_library_file(LIBRARY, &schematic_file())
        .unwrap_err();
    assert!(refusal.starts_with("Being edited by "), "{refusal}");
    // Another cellview of the same library is free.
    let symbol = LibraryFile::cell_view("amp", &View::new("symbol", ViewType::Symbol));
    second.claim_library_file(LIBRARY, &symbol).unwrap();

    first.release_library_locks();
    second
        .claim_library_file(LIBRARY, &schematic_file())
        .unwrap();
    assert!(
        second
            .held_library_lock(LIBRARY, &schematic_file())
            .is_some()
    );
    second
        .break_library_lock(LIBRARY, &schematic_file())
        .unwrap();
    assert!(
        second
            .held_library_lock(LIBRARY, &schematic_file())
            .is_none()
    );
}

#[test]
fn a_file_changed_on_disk_is_named_never_overwritten_and_refreshed_on_request() {
    let scratch = Scratch::new("changed");
    let (mut first, folder) = moved_out(&scratch);
    let mut second = project(&scratch.0.join("second").join("design.rspiceproj"));
    let path = second.library_path_choice(&folder).unwrap().stored;
    second.attach_library(&folder, path).unwrap();
    second
        .set_library_mode(LIBRARY, LibraryMode::Editable)
        .unwrap();

    // The first project saves an edit: the file moves to revision 2.
    annotate(&mut first, "first");
    let mut file = working_file(&first);
    assert!(first.write_library_files(&mut file).is_empty());
    assert_eq!(
        file.libraries.reference(LIBRARY).unwrap().files[&schematic_file()].revision,
        2
    );
    assert_eq!(
        first.library_file_status(LIBRARY, &schematic_file()),
        Some(CellViewStatus::Found {
            revision: 2,
            saved_with: None
        })
    );

    // The second project edited the same file meanwhile; its Save finds
    // the newer file without a check first.
    annotate(&mut second, "second");
    let mut unchecked = working_file(&second);
    let held = second.write_library_files(&mut unchecked);
    assert!(
        held.len() == 1 && held[0].contains("Changed on disk since you started editing"),
        "{held:?}"
    );
    assert_eq!(
        unchecked
            .unsaved_library_files
            .iter()
            .map(|edit| (edit.library.as_str(), edit.file.clone()))
            .collect::<Vec<_>>(),
        [(LIBRARY, schematic_file())],
        "the project file holds the edit"
    );
    assert_eq!(second.check_library_files(), 1);
    assert_eq!(
        second.library_file_status(LIBRARY, &schematic_file()),
        Some(CellViewStatus::ChangedSinceEditing {
            loaded: 1,
            on_disk: 2
        })
    );
    assert!(matches!(
        second.reference_status(LIBRARY),
        Some(ReferenceStatus::ChangedSinceEditing { cellviews: 1 })
    ));
    let mut file = working_file(&second);
    let held = second.write_library_files(&mut file);
    assert!(
        held.len() == 1 && held[0].contains("Changed on disk since you started editing"),
        "{held:?}"
    );
    assert!(
        second
            .refresh_library_files(&[(LIBRARY.to_owned(), schematic_file())])
            .is_err()
    );
    let on_disk = std::fs::read(folder.join(schematic_file().relative_path())).unwrap();

    second
        .keep_my_library_file(LIBRARY, &schematic_file())
        .unwrap();
    assert!(second.write_library_files(&mut file).is_empty());
    assert_ne!(
        std::fs::read(folder.join(schematic_file().relative_path())).unwrap(),
        on_disk
    );
    assert_eq!(
        second.library_file_status(LIBRARY, &schematic_file()),
        Some(CellViewStatus::Found {
            revision: 3,
            saved_with: None
        })
    );

    // The first project, unedited since, takes the file on request.
    assert_eq!(first.check_library_files(), 1);
    assert_eq!(first.refresh_rows().len(), 1);
    let (reloaded, _) = first
        .refresh_library_files(&[(LIBRARY.to_owned(), schematic_file())])
        .unwrap();
    assert_eq!(reloaded, 1);
    assert_eq!(note(&first).as_deref(), Some("second"));
    assert_eq!(first.check_library_files(), 0);
}

/// A second project with the library of `folder`, editable.
fn second_writer(scratch: &Scratch, folder: &Path, name: &str) -> Model {
    let mut model = project(&scratch.0.join(name).join("design.rspiceproj"));
    let path = model.library_path_choice(folder).unwrap().stored;
    model.attach_library(folder, path).unwrap();
    model
        .set_library_mode(LIBRARY, LibraryMode::Editable)
        .unwrap();
    model
}

fn write(model: &mut Model) -> Vec<String> {
    let mut file = working_file(model);
    model.write_library_files(&mut file)
}

/// Another writer opens the library, notes `text` on the amplifier and saves.
fn saved_by_another(scratch: &Scratch, folder: &Path, text: &str) {
    let mut other = second_writer(scratch, folder, text);
    annotate(&mut other, text);
    assert_eq!(write(&mut other), Vec::<String>::new());
    other.release_library_locks();
}

/// "Keep my version" answers for the version on disk when it was chosen. A
/// newer one is asked about again, and so is a file this version of RSpice
/// cannot read: neither is written over unasked.
#[test]
fn keeping_my_version_answers_for_the_version_on_disk_and_no_later_one() {
    let scratch = Scratch::new("kept-over");
    let (mut first, folder) = moved_out(&scratch);
    first.release_library_locks();
    let path = folder.join(schematic_file().relative_path());
    annotate(&mut first, "mine");
    first.release_library_locks();
    saved_by_another(&scratch, &folder, "theirs");
    assert_eq!(write(&mut first).len(), 1);
    first
        .keep_my_library_file(LIBRARY, &schematic_file())
        .unwrap();

    first.release_library_locks();
    saved_by_another(&scratch, &folder, "later");
    let later = std::fs::read(&path).unwrap();
    let held = write(&mut first);
    assert!(
        held.len() == 1 && held[0].contains("Keep my version"),
        "{held:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), later);
    first
        .keep_my_library_file(LIBRARY, &schematic_file())
        .unwrap();
    assert_eq!(write(&mut first), Vec::<String>::new());

    annotate(&mut first, "mine again");
    std::fs::write(&path, b"{\"format\": \"a later one\"}").unwrap();
    let unread = std::fs::read(&path).unwrap();
    let held = write(&mut first);
    assert!(
        held.len() == 1 && held[0].contains("cannot be read here"),
        "{held:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), unread);
    first
        .keep_my_library_file(LIBRARY, &schematic_file())
        .unwrap();
    assert_eq!(write(&mut first), Vec::<String>::new());
    assert_ne!(std::fs::read(&path).unwrap(), unread);
}

/// A cellview whose file changed on disk takes no edit until it is refreshed
/// or the reader keeps the version here, and one whose file may not be
/// written takes none while that stands. One with edits here, and one whose
/// folder cannot be reached, stay editable.
#[test]
fn a_cellview_its_file_refuses_is_read_only_before_the_first_edit() {
    let scratch = Scratch::new("refused-by-file");
    let (mut first, folder) = moved_out(&scratch);
    first.release_library_locks();
    let view = CellViewRef::new(LIBRARY, "amp", "schematic");
    let picked = [(LIBRARY.to_owned(), schematic_file())];
    assert_eq!(first.view_read_only_cause(&view), None);

    saved_by_another(&scratch, &folder, "theirs");
    first.check_library_files();
    assert_eq!(
        first.view_read_only_cause(&view),
        Some(ReadOnlyCause::ChangedOnDisk)
    );
    let _ = first.refresh_library_files(&picked).unwrap();
    assert_eq!(first.view_read_only_cause(&view), None);
    assert_eq!(note(&first).as_deref(), Some("theirs"));

    saved_by_another(&scratch, &folder, "later");
    first.check_library_files();
    first
        .keep_my_library_file(LIBRARY, &schematic_file())
        .unwrap();
    assert_eq!(first.view_read_only_cause(&view), None);
    annotate(&mut first, "mine");
    assert_eq!(write(&mut first), Vec::<String>::new());
    first.release_library_locks();

    annotate(&mut first, "in work");
    saved_by_another(&scratch, &folder, "meanwhile");
    first.check_library_files();
    assert_eq!(
        first.view_read_only_cause(&view),
        None,
        "a view with edits here is not taken from its editor"
    );
    let _ = first
        .take_library_file_from_disk(LIBRARY, &schematic_file())
        .unwrap();

    let path = folder.join(schematic_file().relative_path());
    let allowed = std::fs::metadata(&path).unwrap().permissions();
    let mut refused = allowed.clone();
    refused.set_readonly(true);
    std::fs::set_permissions(&path, refused).unwrap();
    first.read_lock(&view);
    let cause = first.view_read_only_cause(&view);
    std::fs::set_permissions(&path, allowed).unwrap();
    assert_eq!(cause, Some(ReadOnlyCause::FileMarkedReadOnly));
    first.read_lock(&view);
    assert_eq!(first.view_read_only_cause(&view), None);

    let away = scratch.0.join("away");
    std::fs::rename(&folder, &away).unwrap();
    first.check_library_files();
    first.read_lock(&view);
    assert_eq!(first.view_read_only_cause(&view), None);
}

/// A cell another writer added to the folder is found by the next check,
/// listed, and in the catalog once it is refreshed.
#[test]
fn a_cell_added_to_the_folder_is_listed_and_loaded_by_a_refresh() {
    let scratch = Scratch::new("added-cell");
    let (mut first, folder) = moved_out(&scratch);
    first.release_library_locks();
    let mut other = second_writer(&scratch, &folder, "second");
    let mut cell = Cell::new("bandgap");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    other
        .library_manager
        .get_library_mut(LIBRARY)
        .unwrap()
        .add_cell(cell);
    other.workspace.content.schematic_buffers.insert(
        CellViewRef::new(LIBRARY, "bandgap", "schematic").key(),
        Default::default(),
    );
    assert_eq!(write(&mut other), Vec::<String>::new());

    let holds = |model: &Model| {
        let library = model.library_manager.get_library(LIBRARY).unwrap();
        library
            .get_cell("bandgap")
            .is_some_and(|cell| cell.views.contains_key("schematic"))
    };
    assert!(first.check_library_files() > 0);
    assert!(!holds(&first));
    let picked = first
        .refresh_rows()
        .into_iter()
        .map(|row| (row.library, row.file))
        .collect::<Vec<_>>();
    let _ = first.refresh_library_files(&picked).unwrap();
    assert!(holds(&first), "refreshed {picked:?}");
    assert_eq!(first.check_library_files(), 0);
    assert_eq!(write(&mut first), Vec::<String>::new());
}

/// The check that runs beside the frames finds what the one a save makes
/// does, and a cellview that did not change here is not encoded again.
#[test]
fn a_check_beside_the_frames_finds_the_same_and_encodes_only_what_changed() {
    let scratch = Scratch::new("checked-beside");
    let (mut first, folder) = moved_out(&scratch);
    first.release_library_locks();
    saved_by_another(&scratch, &folder, "theirs");
    let follow = |model: &mut Model| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while model.follow_library_files_check() {
            assert!(std::time::Instant::now() < deadline, "the check ends");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    };
    let checked = |model: &mut Model| {
        model.start_checking_library_files();
        follow(model);
    };
    checked(&mut first);
    assert_eq!(first.refresh_rows().len(), 1);
    let session = first.library_files.library(LIBRARY).unwrap();
    let nothing = first.edits_to_find(LIBRARY, session);
    assert!(nothing.is_none(), "nothing changed here since");
    annotate(&mut first, "mine");
    checked(&mut first);
    assert_eq!(
        first.library_file_status(LIBRARY, &schematic_file()),
        Some(CellViewStatus::ChangedSinceEditing {
            loaded: 1,
            on_disk: 2
        })
    );

    // One still under way when a save ends found what was here before it.
    first
        .keep_my_library_file(LIBRARY, &schematic_file())
        .unwrap();
    let edited = |model: &Model| {
        let session = model.library_files.library(LIBRARY).unwrap();
        session.files[&schematic_file()].edited
    };
    annotate(&mut first, "in work");
    first.start_checking_library_files();
    annotate(&mut first, "saved");
    assert_eq!(write(&mut first), Vec::<String>::new());
    follow(&mut first);
    assert!(!edited(&first), "the save wrote every edit");

    annotate(&mut first, "in work again");
    first.start_checking_library_files();
    annotate(&mut first, "saved");
    first.refresh_library_edits();
    follow(&mut first);
    assert!(!edited(&first), "the drawing is as the save wrote it");
}

#[test]
fn a_file_that_cannot_be_written_is_named_and_the_rest_are_written() {
    let scratch = Scratch::new("unwritable");
    let (mut owner, folder) = moved_out(&scratch);
    annotate(&mut owner, "edited");
    let target = folder.join(schematic_file().relative_path());
    std::fs::remove_file(&target).unwrap();
    std::fs::create_dir_all(target.join("in-the-way")).unwrap();
    let mut file = working_file(&owner);
    let held = owner.write_library_files(&mut file);
    assert!(
        held.len() == 1 && held[0].contains("shared_parts/amp/schematic/schematic.json"),
        "{held:?}"
    );
    assert_eq!(file.unsaved_library_files.len(), 1);
    assert_eq!(file.unsaved_library_files[0].file, schematic_file());
}

#[test]
fn a_project_whose_library_folder_is_gone_opens_with_the_library_not_found() {
    let scratch = Scratch::new("missing");
    let (owner, folder) = moved_out(&scratch);
    let mut file = working_file(&owner).without_referenced_libraries();
    std::fs::remove_dir_all(&folder).unwrap();
    let reader = project(&scratch.0.join("first").join("design.rspiceproj"));
    let session = reader.read_referenced_libraries(&mut file);
    assert!(
        file.libraries
            .get_library(LIBRARY)
            .is_some_and(|library| library.cells.is_empty() && library.read_only),
        "a folder that cannot be read is listed with no cells"
    );
    assert!(matches!(
        session.library(LIBRARY).map(|session| &session.load),
        Some(ReferenceLoad::NotFound(Missing::NoFolder(_)))
    ));

    // Put back, the folder reads again, every file at the revision saved.
    let (_again, _) = moved_out(&scratch);
    let mut file = working_file(&owner).without_referenced_libraries();
    let session = reader.read_referenced_libraries(&mut file);
    assert!(
        matches!(
            session.library(LIBRARY).map(|session| &session.load),
            Some(ReferenceLoad::DifferentLibrary(_))
        ),
        "a folder written again holds a library of another identity"
    );
}

/// An edit a checkpoint holds for a library whose folder cannot be read is
/// never dropped: restoring keeps it aside, every save and checkpoint
/// carries it, and the restore after the folder is back puts it over the
/// folder, marked edited.
#[test]
fn an_edit_held_for_a_library_that_cannot_be_read_is_kept_until_it_can_be() {
    let scratch = Scratch::new("pending");
    let folder = scratch.0.join("shared");
    let mut owner = project(&scratch.0.join("design.rspiceproj"));
    with_library(&mut owner);
    owner.move_library_to_folder(LIBRARY, &folder).unwrap();
    annotate(&mut owner, "mine");
    let mut checkpoint = working_file(&owner);
    owner.hold_unsaved_library_files(&mut checkpoint);
    let held = checkpoint
        .unsaved_library_files
        .iter()
        .map(|edit| edit.file.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        held,
        vec![schematic_file()],
        "the checkpoint holds the edit"
    );

    let away = scratch.0.join("away");
    std::fs::rename(&folder, &away).unwrap();
    let restore = |model: &Model, file: &ProjectFile| {
        let mut file = file.clone();
        let unsaved = std::mem::take(&mut file.unsaved_library_files);
        let mut session = model.read_referenced_libraries(&mut file);
        model.restore_unsaved_library_files(&mut file, &mut session, unsaved);
        (file, session)
    };
    let (_, session) = restore(&owner, &checkpoint);
    assert_eq!(session.pending().len(), 1, "kept aside, not dropped");

    owner.library_files = session;
    let mut again = working_file(&owner);
    owner.hold_unsaved_library_files(&mut again);
    assert_eq!(
        again.unsaved_library_files.len(),
        1,
        "a checkpoint carries it"
    );

    std::fs::rename(&away, &folder).unwrap();
    let (file, session) = restore(&owner, &again);
    assert!(session.pending().is_empty(), "the reading takes it");
    let state = &session.library(LIBRARY).unwrap().files[&schematic_file()];
    assert!(state.edited, "marked edited");
    assert_eq!(state.on_disk, OnDisk::AsLoaded, "over the folder as it was");
    assert_eq!(
        file.libraries.get_library(LIBRARY).unwrap().cells["amp"].views["schematic"]
            .metadata
            .get("note")
            .map(String::as_str),
        Some("mine")
    );
}

const RESISTOR: &str = "module vres(p, n);\nendmodule\n";

fn source_view() -> CellViewRef {
    CellViewRef::new(LIBRARY, "vres", "veriloga")
}

fn source_file() -> LibraryFile {
    LibraryFile::cell_view("vres", &View::new("veriloga", ViewType::VerilogA))
}

fn source(model: &Model) -> &crate::state::ProjectSourceBundle {
    model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&crate::state::ProjectSourceOwner::cell_view(source_view()))
        .expect("the cell's source")
}

/// Add `line` to the cell's source, as typing it does.
fn type_line(model: &mut Model, line: &str) {
    let (id, path, text) = {
        let source = source(model);
        (
            source.id(),
            source.root().logical_path().to_owned(),
            format!("{}{line}\n", source.root().content()),
        )
    };
    assert!(
        model
            .workspace
            .content
            .replace_project_source_bundle_file(id, &path, text)
            .unwrap()
    );
}

/// `model` with the library `shared_parts`, one cell of it a Verilog-A
/// source kept in the file it returns, beside the project.
fn with_source_in_a_file(model: &mut Model, project_folder: &Path) -> PathBuf {
    std::fs::create_dir_all(project_folder).unwrap();
    with_library(model);
    let mut cell = Cell::new("vres");
    cell.add_view(View::new("veriloga", ViewType::VerilogA));
    model
        .library_manager
        .get_library_mut(LIBRARY)
        .unwrap()
        .add_cell(cell);
    let mut bundle = crate::state::ProjectSourceBundle::try_new(
        crate::state::ProjectSourceOwner::cell_view(source_view()),
        "vres.va",
        RESISTOR,
        [],
        [],
    )
    .unwrap();
    crate::state::workspace::keep_bundle_in_file(&mut bundle, None, Some(project_folder)).unwrap();
    model
        .workspace
        .content
        .project_sources
        .insert_bundle(bundle)
        .unwrap();
    project_folder.join("vres.va")
}

/// The source of a library's cell is in the library alone. The file it had
/// beside its author's project is read no more once the library has a folder
/// of its own, so what another project saves in the library stays.
#[test]
fn a_file_beside_one_project_never_replaces_the_source_a_shared_library_holds() {
    let scratch = Scratch::new("veriloga");
    let (beside, folder) = (
        scratch.0.join("first"),
        scratch.0.join("libraries").join(LIBRARY),
    );
    let mut author = project(&beside.join("design.rspiceproj"));
    let private = with_source_in_a_file(&mut author, &beside);
    type_line(&mut author, "// typed, not saved");
    let embedded = project_bytes(&author);
    author.move_library_to_folder(LIBRARY, &folder).unwrap();
    assert_eq!(source(&author).file(), None);
    assert_eq!(source(&author).root().logical_path(), "vres.va");
    let with_edit = format!("{RESISTOR}// typed, not saved\n");
    assert_eq!(source(&author).root().content(), with_edit);
    step(&mut author, false);
    assert_eq!(
        project_bytes(&author),
        embedded,
        "Undo keeps the file again"
    );
    step(&mut author, true);
    assert_eq!(source(&author).file(), None);

    let mut colleague = project(&scratch.0.join("second").join("design.rspiceproj"));
    let path = colleague.library_path_choice(&folder).unwrap().stored;
    colleague.attach_library(&folder, path).unwrap();
    colleague
        .set_library_mode(LIBRARY, LibraryMode::Editable)
        .unwrap();
    type_line(&mut colleague, "// theirs");
    let mut file = working_file(&colleague);
    assert!(colleague.write_library_files(&mut file).is_empty());

    author.check_library_files();
    let (reloaded, _) = author
        .refresh_library_files(&[(LIBRARY.to_owned(), source_file())])
        .unwrap();
    assert_eq!(reloaded, 1);
    // What Compile, Run and an open do, then what Save does.
    let sources = &mut author.workspace.content.project_sources;
    let read = crate::state::workspace::read_source_files(sources, Some(&beside));
    assert!(
        read.changed.is_empty() && read.problems.is_empty(),
        "{read:?}"
    );
    assert!(
        crate::state::workspace::write_source_files(sources)
            .unwrap()
            .is_empty()
    );
    let theirs = format!("{with_edit}// theirs\n");
    assert_eq!(source(&author).root().content(), theirs);
    let mut file = working_file(&author);
    assert!(author.write_library_files(&mut file).is_empty());
    assert_eq!(
        file.libraries.reference(LIBRARY).unwrap().files[&source_file()].revision,
        2,
        "the author's save has nothing to write"
    );
    assert_eq!(std::fs::read_to_string(private).unwrap(), RESISTOR);
}

/// A library file written with a file beside its author's project named in
/// it is read as the text it holds.
#[test]
fn a_library_file_that_names_its_authors_file_is_read_as_its_text() {
    let scratch = Scratch::new("veriloga-named");
    let beside = scratch.0.join("first");
    let mut author = project(&beside.join("design.rspiceproj"));
    with_source_in_a_file(&mut author, &beside);
    let view = View::new("veriloga", ViewType::VerilogA);
    let mut record = rspice_design::library::folder::CellViewFile::of_view(&view, 1);
    record.source = Some(source(&author).clone());
    let bytes = encode_library_file(&record).unwrap().bytes;
    let read = rspice_design::library::folder::CellViewFile::decode(&bytes)
        .unwrap()
        .source
        .expect("the source is read");
    assert_eq!(read.file(), None);
    assert_eq!(read.root().logical_path(), "vres.va");
    assert_eq!(read.root().content(), RESISTOR);
}

/// A new Verilog-A device made in a library kept in a folder of its own is
/// text in the library, and leaves no file beside the project it was made in.
#[test]
fn a_new_device_of_a_shared_library_leaves_no_file_beside_its_project() {
    let scratch = Scratch::new("new-device");
    let (model, _folder) = moved_out(&scratch);
    let mut libraries = model.library_manager.clone();
    libraries
        .edit_library(LIBRARY)
        .unwrap()
        .add_cell(Cell::new("vres"));
    let mut sources = model.workspace.content.project_sources.clone();
    crate::workbench::app_state::model::seed_veriloga_view(
        &model,
        &mut libraries,
        &mut sources,
        &source_view(),
        &[],
    )
    .unwrap();
    let source = sources
        .bundle_for_owner(&crate::state::ProjectSourceOwner::cell_view(source_view()))
        .unwrap();
    assert_eq!(source.file(), None);
    assert_eq!(source.root().logical_path(), "vres.va");
    assert!(!scratch.0.join("first").join("vres.va").exists());
}

/// The waivers of a drawing are refused where any other edit of it is: while
/// someone else holds its library file, though the drawing is not in front,
/// and while it is open as a read-only reference.
#[test]
fn a_waiver_is_refused_where_its_drawing_takes_no_edit() {
    use crate::workbench::app_state::waivers::StoredWaiverEdit;

    let scratch = Scratch::new("waiver-locks");
    let (mut model, folder) = moved_out(&scratch);
    let amp = CellViewRef::new(LIBRARY, "amp", "schematic");
    assert_eq!(model.waiver_edit_refusal(&amp), None);
    let holder = LibraryFileLock {
        user: "jsmith".to_owned(),
        computer: "LAB-PC3".to_owned(),
        process: 4242,
        project: "elsewhere.rspiceproj".to_owned(),
        since_unix_ms: 0,
    };
    rspice_project::library_folder::take_library_lock(&folder, &schematic_file(), &holder, &|_| {
        None
    })
    .unwrap();
    assert_eq!(
        model
            .edit_held_waivers(
                &amp,
                StoredWaiverEdit::Remove {
                    rule: "DRC-FLOATING-NODE".into(),
                    object: "component:1".to_owned(),
                }
            )
            .err(),
        Some(format!(
            "{} is being edited by jsmith on LAB-PC3.",
            amp.display_path()
        ))
    );
    model.workspace.open_view(amp.clone(), ViewType::Schematic);
    model.workspace.content.set_active_read_only_reference(true);
    assert_eq!(
        model.waiver_edit_refusal(&amp),
        Some(format!(
            "{} is open as a read-only reference",
            amp.display_path()
        ))
    );
}

/// A project beside the author's that attaches `folder`, read-only as a
/// library is attached.
fn attached(scratch: &Scratch, folder: &Path) -> Model {
    let mut model = project(&scratch.0.join("second").join("design.rspiceproj"));
    let path = model.library_path_choice(folder).unwrap().stored;
    model.attach_library(folder, path).unwrap();
    model
}

/// Compiling a cell of a read-only library, or a run that compiles it,
/// changes no file of the library, so the project still saves. What the
/// compile said is the project's, and is there when the project opens again.
#[test]
fn a_compile_changes_no_library_file_and_its_history_is_the_projects() {
    use crate::workbench::app_state::model::{
        CompileRecordInputs, compile_project_bundle_receipt, compile_record,
    };

    let scratch = Scratch::new("compiled");
    let beside = scratch.0.join("first");
    let folder = scratch.0.join("libraries").join(LIBRARY);
    let mut author = project(&beside.join("design.rspiceproj"));
    with_source_in_a_file(&mut author, &beside);
    author.move_library_to_folder(LIBRARY, &folder).unwrap();

    let mut reader = attached(&scratch, &folder);
    let id = source(&reader).id();
    let receipt = compile_project_bundle_receipt(
        reader.workspace.content.project.id(),
        source(&reader),
        Some("vres"),
    )
    .unwrap();
    let report = receipt.compilation.report();
    let attempt = compile_record(
        source(&reader),
        CompileRecordInputs {
            report: Some(report),
            diagnostics: &[],
            selected_module: Some("vres"),
            duration: None,
            trigger: crate::state::ProjectSourceCompileTrigger::Run,
            passed: true,
        },
    )
    .unwrap();
    let content = &mut reader.workspace.content;
    content
        .append_project_source_qualification(id, attempt)
        .unwrap();
    content.project_sources.mark_bundle_validated(id).unwrap();
    assert!(
        matches!(
            reader.publish_compiled_interface(&source_view(), report, false),
            crate::state::VerilogAInterfaceOutcome::Refused(reason)
                if reason.contains("read-only")
        ),
        "the cell keeps the interface its library gives it"
    );

    reader.check_library_files();
    assert_eq!(reader.unsaved_library_files(), []);
    let mut file = working_file(&reader);
    assert!(reader.write_library_files(&mut file).is_empty());
    let text =
        rspice_project::serialize_project_file(&file.without_referenced_libraries()).unwrap();
    let mut again: ProjectFile = serde_json::from_str(&text).unwrap();
    again.workspace.project.path = reader.workspace.content.project.path.clone();
    let _ = reader.read_referenced_libraries(&mut again);
    let read = again
        .workspace
        .project_sources
        .get_bundle(id)
        .expect("the library's source");
    assert!(read.validation_is_current());
    assert_eq!(read.qualifications(), source(&reader).qualifications());
    assert!(again.workspace.library_compiles.is_empty());

    reader.detach_library(LIBRARY).unwrap();
    assert!(reader.workspace.content.library_compiles.is_empty());
}

/// Reading a library never touches a source of another: beside an embedded
/// copy of it, renamed and edited, the library's own source is read under an
/// identity of its own, and its folder has nothing to be written.
#[test]
fn attaching_a_library_leaves_the_source_of_its_renamed_copy() {
    let scratch = Scratch::new("copy");
    let beside = scratch.0.join("first");
    let folder = scratch.0.join("libraries").join(LIBRARY);
    let mut author = project(&beside.join("design.rspiceproj"));
    with_source_in_a_file(&mut author, &beside);
    author.move_library_to_folder(LIBRARY, &folder).unwrap();

    let mut model = project(&scratch.0.join("second").join("design.rspiceproj"));
    model.embed_library_from_folder(&folder).unwrap();
    type_line(&mut model, "// mine");
    let _ = model.rename_library(LIBRARY, "mine").unwrap();
    let mine = |model: &Model| {
        let owner = CellViewRef::new("mine", "vres", "veriloga");
        model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&crate::state::ProjectSourceOwner::cell_view(owner))
            .expect("the copy's source")
            .clone()
    };
    let copy = mine(&model);
    let before = project_bytes(&model);
    let path = model.library_path_choice(&folder).unwrap().stored;
    model.attach_library(&folder, path).unwrap();
    assert_eq!(mine(&model), copy);
    assert_eq!(source(&model).root().content(), RESISTOR);
    let id = source(&model).id();
    assert_ne!(id, copy.id());
    model.check_library_files();
    assert_eq!(model.unsaved_library_files(), []);
    let mut again = working_file(&model).without_referenced_libraries();
    let _ = model.read_referenced_libraries(&mut again);
    assert!(
        again.workspace.project_sources.get_bundle(id).is_some(),
        "the identity is the same each time the library is read"
    );

    step(&mut model, false);
    assert_eq!(project_bytes(&model), before);
}
