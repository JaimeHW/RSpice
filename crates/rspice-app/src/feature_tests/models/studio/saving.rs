//! Save in the model editor writes the model into the project's own models
//! through the project's history: Undo takes the save back, a run reads the
//! model saved, and it is there when the project is opened again, written as
//! it was typed. Discard puts the text back as it was saved.

#![cfg(not(target_arch = "wasm32"))]

use super::*;
use crate::workbench::app_state::AppState;
use rspice_app_models::workbench::surfaces::workspace::{SourceKey, open_new_card, save_edit};
use rspice_app_state::state::TextSnapshot;

/// A folder of its own under the temporary folder, gone when dropped.
pub(super) struct Folder(pub(super) PathBuf);

impl Folder {
    pub(super) fn new() -> Self {
        let folder =
            std::env::temp_dir().join(format!("rspice-models-saving-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&folder).expect("the folder is made");
        Self(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// The card the run reads for `model`, in lower case; none when it reads no
/// card of that name.
fn card_run(state: &AppState, model: &str) -> Option<String> {
    state
        .model
        .run_reference_model_cards()
        .expect("the project runs")
        .join("\n")
        .to_ascii_lowercase()
        .lines()
        .find(|line| line.starts_with(&format!(".model {model} ")))
        .map(str::to_owned)
}

/// The saturation current a card the run reads sets.
fn saturation_current(card: &str) -> Option<f64> {
    card.split([' ', '(', ')'])
        .find_map(|word| word.strip_prefix("is="))
        .and_then(|value| value.parse().ok())
}

/// Put a diode `D1` reading the model `model` on the sheet.
fn bind_diode(state: &mut AppState, model: &str) {
    let id = state
        .model
        .schematic
        .add_component(ComponentType::Diode, Point::new(0, 80));
    let component = state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the diode is placed");
    component.name = "D1".to_owned();
    component.value = model.to_owned();
}

/// A new model's first Save creates it in the project's own models; Undo
/// takes the save back and Redo puts it back; a diode reading it runs on it;
/// and it is there, as saved, when the project is opened again.
#[test]
fn a_new_model_saved_in_the_editor_is_in_the_project_when_it_is_opened_again() {
    let folder = Folder::new();
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.model_library_manager.clear();
    open_new_card(&mut app.state.models.workspace, "dsaved", "D");
    app.state
        .models
        .workspace
        .editing
        .as_mut()
        .expect("the new card is open")
        .text = TextSnapshot::from(".model dsaved D(IS=2e-14)".to_owned());
    let mut studio = ModelsStudio::open(app);

    studio.click(|label| label == "Save");
    let state = &studio.app.state;
    let library = state
        .model
        .model_library_manager
        .get_library("dsaved project")
        .expect("Save made the model one of the project's own");
    assert!(library.source_authority.is_project_owned());
    assert!(library.models.contains_key("dsaved"));
    let edit = state
        .models
        .workspace
        .editing
        .as_ref()
        .expect("the model stays open");
    assert!(
        !edit.new && !edit.unsaved(),
        "the model is saved, with no changes left"
    );
    assert_eq!(edit.library.as_deref(), Some("dsaved project"));

    let undone = studio
        .app
        .state
        .undo_project_design()
        .expect("Undo succeeds")
        .expect("the save is one step of the project's history");
    assert!(
        studio
            .app
            .state
            .model
            .model_library_manager
            .get_library("dsaved project")
            .is_none(),
        "Undo took the save back ({undone})"
    );
    studio
        .app
        .state
        .redo_project_design()
        .expect("Redo succeeds")
        .expect("Redo has the save to put back");

    bind_diode(&mut studio.app.state, "dsaved");
    let card = card_run(&studio.app.state, "dsaved").expect("the run reads the saved model");
    assert!(
        saturation_current(&card).is_some_and(|is| (is - 2e-14).abs() < 1e-20),
        "the run reads the card as saved: {card}"
    );

    let path = folder.0.join("saved.rspiceproj");
    assert!(studio.app.state.save_project_to_path(&path));
    let mut opened = AppState::default();
    assert!(opened.load_project_from_path(&path));
    let library = opened
        .model
        .model_library_manager
        .get_library("dsaved project")
        .expect("the saved model is in the project opened again");
    assert!(library.source_authority.is_project_owned());
    let card = card_run(&opened, "dsaved").expect("the project opened again runs on it");
    assert!(
        saturation_current(&card).is_some_and(|is| (is - 2e-14).abs() < 1e-20),
        "and reads it as saved: {card}"
    );
}

/// Edit a copy in this project, then Save, puts the copy in the project's
/// own models and leaves the file it was copied from as it was; the copy
/// edited and saved again is one revision of the same model; Discard puts
/// its text back as it was saved.
#[test]
fn a_copy_edited_in_this_project_is_saved_there_and_discard_reverts_it() {
    let folder = Folder::new();
    let mut app = one_model_project(&folder.0);
    app.state.open_project_session();
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: nch,"));
    studio.click(|label| label == "Edit a copy in this project");
    assert!(
        studio
            .app
            .state
            .models
            .workspace
            .editing
            .as_ref()
            .is_some_and(|edit| edit.new),
        "the copy opens, new to the project"
    );

    studio.click(|label| label == "Save");
    let manager = &studio.app.state.model.model_library_manager;
    let copy = manager
        .get_library("nch project")
        .expect("the copy is one of the project's own models");
    assert!(copy.source_authority.is_project_owned());
    assert!(copy.models.contains_key("nch"));
    assert_eq!(
        std::fs::read_to_string(folder.0.join("alpha.lib")).expect("the file copied from"),
        "* alpha process\n* typical corner\n.model nch NMOS (LEVEL=1 VTO=0.7)\n",
        "the file copied from is as it was"
    );

    let edited = ".model nch NMOS (LEVEL=1 VTO=0.55)";
    studio
        .app
        .state
        .models
        .workspace
        .editing
        .as_mut()
        .expect("the copy stays open")
        .text = TextSnapshot::from(edited.to_owned());
    studio.pass(Vec::new());
    studio.click(|label| label == "Save");
    let state = &studio.app.state;
    let copy = state
        .model
        .model_library_manager
        .get_library("nch project")
        .expect("the copy is still the project's");
    let vto = copy
        .models
        .get("nch")
        .and_then(|card| card.parameters.get("vto"));
    assert_eq!(vto, Some(&0.55), "the second Save revised the copy");
    let listed = state
        .model
        .parts_index()
        .part_named("nch project", "nch")
        .and_then(|part| part.text.clone())
        .expect("the page lists the copy");
    assert!(
        listed.contains("0.55"),
        "and the page shows it as saved: {listed}"
    );
    assert_eq!(
        state
            .model
            .model_library_manager
            .libraries_sorted()
            .into_iter()
            .filter(|library| library.source_authority.is_project_owned())
            .count(),
        1,
        "and made no second copy"
    );

    studio
        .app
        .state
        .models
        .workspace
        .editing
        .as_mut()
        .expect("the copy stays open")
        .text = TextSnapshot::from(".model nch NMOS (LEVEL=1 VTO=0.4)".to_owned());
    studio.pass(Vec::new());
    studio.click(|label| label == "Discard");
    let edit = studio
        .app
        .state
        .models
        .workspace
        .editing
        .as_ref()
        .expect("Discard keeps a saved model open");
    assert!(!edit.unsaved(), "Discard let the changes go");
    assert!(
        edit.text.to_string().contains("0.55"),
        "and put back the text as saved: {}",
        edit.text
    );
}

/// Save writes the card as it was typed: its names, their order and its
/// numbers in the forms typed, never as a store renders a number. The
/// project opened again shows it so on the Text tab, and the netlist it
/// exports reads it so.
#[test]
fn a_saved_card_keeps_the_forms_it_was_typed_in() {
    let folder = Folder::new();
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.model_library_manager.clear();
    open_new_card(&mut app.state.models.workspace, "dtyped", "D");
    app.state
        .models
        .workspace
        .editing
        .as_mut()
        .expect("the new card is open")
        .text = TextSnapshot::from(
        ".model dtyped D(is=10f cjo=2e-14 n=1.05)\n* temperature data from bench".to_owned(),
    );
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label == "Save");
    bind_diode(&mut studio.app.state, "dtyped");
    let path = folder.0.join("typed.rspiceproj");
    assert!(studio.app.state.save_project_to_path(&path));

    let mut opened = RSpiceApp::test_instance();
    assert!(opened.state.load_project_from_path(&path));
    let mut studio = ModelsStudio::open(opened);
    studio.click(|label| label.starts_with("Name: dtyped,"));
    studio.click(|label| label == "Text");
    let shown = studio
        .painted
        .iter()
        .map(|(text, _)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        shown.contains(".model dtyped D(is=10f cjo=2e-14 n=1.05)")
            && shown.contains("temperature data from bench"),
        "the Text tab shows the card as it was typed: {shown}"
    );

    let deck = folder.0.join("export").join("typed.spice");
    crate::feature_tests::code::netlist_export::export_spice(&mut studio.app, &deck);
    let exported = std::fs::read_dir(deck.parent().expect("the export's folder"))
        .expect("the export's folder lists")
        .filter_map(|entry| std::fs::read_to_string(entry.ok()?.path()).ok())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        exported.contains("cjo=2e-14"),
        "the exported netlist reads the card as it was typed: {exported}"
    );
}

/// A run reads the first of the project's own models of a name, so a second
/// one is refused: a new model's, and a copy's whose own model is renamed to
/// a name another has.
#[test]
fn a_second_model_of_a_name_the_project_has_is_not_saved() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.model_library_manager.clear();
    let mut studio = ModelsStudio::open(app);
    let mut save = |name: &str, text: &str| {
        let workspace = &mut studio.app.state.models.workspace;
        if !name.is_empty() {
            open_new_card(workspace, name, "D");
        }
        let edit = workspace.editing.as_mut().expect("a model is being edited");
        edit.text = TextSnapshot::from(text.to_owned());
        studio.pass(Vec::new());
        let state = &mut studio.app.state;
        save_edit(
            &mut state.models.workspace,
            &mut state.model,
            &state.platform,
        )
    };
    save("D1", ".model D1 D(IS=1n)").expect("the first D1 is saved");
    save("D2", ".model D2 D(IS=1n)").expect("D2 is saved");
    let refusal = save("", ".model d1 D(IS=2n)").expect_err("the project has a D1");
    assert!(refusal.contains("named d1"), "{refusal}");
    save("", ".model D3 D(IS=2n)").expect("a free name is saved");
    let refusal = save("D1", ".model D1 D(IS=3n)").expect_err("the project has a D1");
    assert!(refusal.contains("named D1"), "{refusal}");
}

/// The project's own `nch` on the page, then the vendor's again: a copy of
/// that one asks which to open, and New model of the name opens the one the
/// project has rather than making a second.
#[test]
fn a_model_the_project_has_is_opened_in_place_of_a_second() {
    let folder = Folder::new();
    let mut app = one_model_project(&folder.0);
    app.state.open_project_session();
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: nch,"));
    studio.click(|label| label == "Edit a copy in this project");
    studio.click(|label| label == "Save");
    let opened = |studio: &ModelsStudio| {
        let workspace = &studio.app.state.models.workspace;
        let edit = workspace.editing.as_ref();
        let edit = edit.filter(|_| workspace.editor_shown);
        let edit = edit.expect("a model is open in the editor");
        (edit.key.clone(), edit.new)
    };
    let own = ("nch project\u{1f}nch".to_owned(), false);
    let copy_the_vendors = |studio: &mut ModelsStudio, answer: &str| {
        studio.click(|label| label == "Parts");
        studio.app.state.models.workspace.selected = Some("alpha\u{1f}nch".to_owned());
        studio.pass(Vec::new());
        studio.click(|label| label == "Edit a copy in this project");
        studio.click(|label| label == answer);
    };
    copy_the_vendors(&mut studio, "Open it");
    assert_eq!(opened(&studio), own);
    copy_the_vendors(&mut studio, "Make another copy");
    let (key, new) = opened(&studio);
    assert!(new && key != own.0, "another copy is open: {key}");

    let workspace = &mut studio.app.state.models.workspace;
    workspace.editing = None;
    workspace.creating = Some(Default::default());
    if let Some(creating) = &mut workspace.creating {
        creating.name = "NCH".to_owned();
    }
    studio.pass(Vec::new());
    studio.click(|label| label == "Create");
    assert!(
        studio.app.state.models.workspace.creating.is_some(),
        "the name is taken, so nothing is created"
    );
    studio.click(|label| label == "Open it");
    assert_eq!(opened(&studio), own);
}

/// Discard on a model never saved asks before the reader's own work goes:
/// closing the question keeps it, Don't save lets it go. A copy as it was opened holds
/// none and goes at once.
#[test]
fn discard_asks_before_it_lets_a_model_never_saved_go() {
    let folder = Folder::new();
    let mut app = one_model_project(&folder.0);
    app.state.open_project_session();
    let mut studio = ModelsStudio::open(app);
    let open = |studio: &ModelsStudio| studio.app.state.models.workspace.editing.is_some();
    let copy = |studio: &mut ModelsStudio| {
        studio.click(|label| label == "Edit a copy in this project");
        assert!(open(studio), "the copy is open in the editor");
    };
    studio.click(|label| label.starts_with("Name: nch,"));
    copy(&mut studio);
    studio.click(|label| label == "Discard");
    assert!(!open(&studio), "a copy with no change goes at once");

    copy(&mut studio);
    let edit = studio.app.state.models.workspace.editing.as_mut();
    edit.expect("the copy is open").text =
        TextSnapshot::from(".model nch NMOS (LEVEL=1 VTO=0.4)".to_owned());
    studio.pass(Vec::new());
    studio.click(|label| label == "Discard");
    studio.click(|label| label == "Close (Esc)");
    let edit = studio.app.state.models.workspace.editing.as_ref();
    assert!(
        edit.is_some_and(|edit| edit.text.to_string().contains("0.4")),
        "closing the question keeps the copy and its changes"
    );
    studio.click(|label| label == "Discard");
    studio.click(|label| label == "Don't save");
    assert!(!open(&studio), "Don't save lets the copy go");
}

/// The RSpice library's 2N3904 in hand on the page, and its key.
fn shipped_part_in_hand() -> (ModelsStudio, String) {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.model_library_manager.clear();
    let index = app.state.model.parts_index();
    let shipped = (index.parts.iter())
        .find(|part| part.name == "2N3904" && part.is_library_device())
        .expect("RSpice ships the 2N3904");
    app.state.models.workspace.selected = Some(shipped.key.clone());
    (ModelsStudio::open(app), shipped.key.clone())
}

/// A shipped part stays the library's while a copy of it is not saved: its
/// row carries no mark, and its page has its own curves and both its
/// commands. The copy stands in the list as the project's own, marked, and
/// Edit opens it again from there; once saved it is in hand where it stood.
#[test]
fn a_shipped_part_stays_the_librarys_while_a_copy_of_it_is_not_saved() {
    let (mut studio, shipped) = shipped_part_in_hand();
    studio.click(|label| label == "Edit a copy in this project");
    studio.click(|label| label == "Parts");
    let marked = |studio: &ModelsStudio| {
        (studio.announcements().into_iter())
            .filter(|label| label.starts_with("Name: 2N3904,"))
            .map(|label| label.contains("unsaved changes"))
            .collect::<Vec<_>>()
    };
    let says = |studio: &ModelsStudio, words: &str| {
        (studio.painted.iter()).any(|(text, _)| text.contains(words))
    };
    assert_eq!(marked(&studio), [true, false], "the copy, then the part");
    let state = &studio.app.state.models;
    assert_eq!(state.workspace.selected, Some(shipped));
    let curves = state.curve_model_shown().expect("the curves are shown");
    let curves = curves.expect("the shipped part has curves");
    assert!(!curves.libraries[curves.own].project_owned);
    assert!(!says(&studio, "Not saved yet"));
    assert!(!studio.announces(|label| label == "Edit"));
    assert!(studio.announces(|label| label == "Place"));

    // A copy of the part again is the one not saved yet.
    let edits_the_copy = |studio: &ModelsStudio| {
        let workspace = &studio.app.state.models.workspace;
        let edit = workspace.editing.as_ref().filter(|edit| edit.new);
        workspace.editor_shown && workspace.switching.is_none() && edit.is_some()
    };
    studio.click(|label| label == "Edit a copy in this project");
    assert!(edits_the_copy(&studio));
    studio.click(|label| label == "Parts");

    let copy = |label: &str| label.starts_with("Name: 2N3904, unsaved changes");
    studio.click(copy);
    assert!(says(&studio, "Not saved yet"));
    assert!(says(&studio, "2N3904 project"));
    let curves = studio.app.state.models.curve_model_shown();
    assert!(curves.is_some_and(|curves| curves.is_ok()));
    studio.click(|label| label == "Edit");
    assert!(edits_the_copy(&studio));
    studio.click(|label| label == "Save");
    studio.click(|label| label == "Parts");
    let selected = studio.app.state.models.workspace.selected.as_deref();
    assert_eq!(selected, Some("2N3904 project\u{1f}2N3904"));
    assert_eq!(marked(&studio), [false, false]);
}

/// The page stays on a copy that is not saved as its text gives it another
/// name, and goes back to the part it was made of once it is let go.
#[test]
fn the_page_follows_a_copy_that_is_not_saved() {
    let (mut studio, shipped) = shipped_part_in_hand();
    studio.click(|label| label == "Edit a copy in this project");
    studio.click(|label| label == "Parts");
    let workspace = &mut studio.app.state.models.workspace;
    workspace.scope = SourceKey::File("2N3904 project".to_owned());
    studio.pass(Vec::new());
    studio.click(|label| label.starts_with("Name: 2N3904, unsaved changes"));
    studio.click(|label| label == "Edit");
    let workspace = &mut studio.app.state.models.workspace;
    let edit = workspace.editing.as_mut().expect("the copy is open");
    let named = edit.text.to_string().replace("2N3904", "Q_BENCH");
    edit.text = TextSnapshot::from(named);
    studio.pass(Vec::new());
    studio.click(|label| label == "Parts");
    let workspace = &studio.app.state.models.workspace;
    assert_eq!(
        workspace.scope,
        SourceKey::File("Q_BENCH project".to_owned())
    );
    assert!(studio.announces(|label| label.starts_with("Name: Q_BENCH, unsaved changes")));

    studio.click(|label| label == "Edit");
    studio.click(|label| label == "Discard");
    studio.click(|label| label == "Don't save");
    let workspace = &studio.app.state.models.workspace;
    assert_eq!(workspace.scope, SourceKey::All);
    assert_eq!(workspace.selected, Some(shipped));
}
