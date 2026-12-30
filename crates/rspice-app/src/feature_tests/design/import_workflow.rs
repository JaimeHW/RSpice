//! Import LTspice symbol driven through a whole application: a vendor's
//! `.asy` binds the subcircuit it names, through its pins in `SpiceOrder`,
//! and the cell it makes is a part the shelf places.

use std::path::{Path, PathBuf};

use egui::accesskit::Role;

use crate::feature_tests::replay::Replay;
use rspice_app_design::workbench::app::dialogs::symbol_definition::import_workflow::{
    BROWSE, IMPORT, TITLE, import_candidate,
};
use rspice_app_design::workbench::app::dialogs::symbol_definition::{
    SymbolModelFile, open_symbol_import_dialog,
};
use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};
use rspice_app_state::state::{CellViewRef, SymbolSourceContract};
use rspice_app_workbench::workbench::framework::command_registry::{CommandAvailability, ids};

/// A directory of its own holding the vendor's model file.
struct Vendor(PathBuf);

impl Vendor {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "rspice-asy-import-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("fixture directory");
        std::fs::write(
            dir.join("testamp.lib"),
            "* RSpice test amplifier\n\
             .subckt TESTAMP 1 2 99 50 45\n\
             E1 45 0 1 2 1e5\n\
             R1 99 50 1meg\n\
             .ends TESTAMP\n",
        )
        .expect("model file");
        Self(dir)
    }

    fn model_file(&self) -> PathBuf {
        self.0.join("testamp.lib")
    }
}

impl Drop for Vendor {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// The vendor's symbol for `TESTAMP`: an amplifier whose pins are named
/// as LTspice names them.
fn testamp_asy() -> String {
    let mut asy = "Version 4\nSymbolType CELL\n\
                   LINE Normal -32 -32 32 0\nLINE Normal -32 32 32 0\n\
                   LINE Normal -32 -32 -32 32\n\
                   SYMATTR Prefix X\nSYMATTR SpiceModel TESTAMP\n\
                   SYMATTR ModelFile lib/sub/testamp.lib\n"
        .to_owned();
    for (order, (name, x, y)) in [
        ("In+", -48, 16),
        ("In-", -48, -16),
        ("V+", 0, -48),
        ("V-", 0, 48),
        ("OUT", 48, 0),
    ]
    .into_iter()
    .enumerate()
    {
        asy.push_str(&format!(
            "PIN {x} {y} NONE 0\nPINATTR PinName {name}\nPINATTR SpiceOrder {}\n",
            order + 1
        ));
    }
    asy
}

/// An open project whose model libraries hold the vendor's `TESTAMP`, with
/// Import LTspice symbol open on its library.
fn importing(model_file: &Path) -> Replay {
    importing_with(Some(model_file))
}

/// [`importing`], into a project with no model file when there is none.
fn importing_with(model_file: Option<&Path>) -> Replay {
    let mut replay = Replay::new();
    let state = &mut replay.app.state;
    if let Some(model_file) = model_file {
        state
            .model
            .model_library_manager
            .load_library_file(model_file, None)
            .expect("model library imports");
    }
    open_symbol_import_dialog(
        &mut state.design.symbol_import,
        &state.model,
        &mut state.workbench,
        &state.platform,
    );
    assert!(state.design.symbol_import.open);
    replay
}

/// The symbol binds the subcircuit its `SpiceModel` names, its terminals
/// its own pins in `SpiceOrder`; Import makes the cell, opens its symbol,
/// and the shelf places it.
#[test]
fn an_ltspice_symbol_makes_a_part_bound_to_the_subcircuit_it_names() {
    let vendor = Vendor::new();
    let mut replay = importing(&vendor.model_file());
    let draft = &mut replay.app.state.design.symbol_import;
    draft.accept_source("testamp.asy".to_owned(), testamp_asy());
    assert_eq!(
        draft.cell_name, "testamp",
        "the cell is named after the file"
    );
    let library = draft.library.clone();

    let preview = import_candidate(draft, &replay.app.state.model)
        .expect("the symbol binds the model it names");
    let SymbolSourceContract::Model { model, ports } = &preview.definition.source;
    assert_eq!(model.model, "TESTAMP");
    assert_eq!(
        ports
            .iter()
            .map(|port| port.name.as_str())
            .collect::<Vec<_>>(),
        ["In_p", "In_n", "V_p", "V_n", "OUT"]
    );

    let shown = replay.frames(Vec::new());
    assert!(
        shown
            .iter()
            .any(|control| control.role == Role::Dialog && control.label == TITLE)
    );
    assert!(
        shown
            .iter()
            .any(|control| control.value == "Preview: the symbol, 5 pins"),
        "the form draws the symbol before it is made"
    );
    replay.click(IMPORT, Role::Button);

    let state = &replay.app.state;
    assert!(!state.design.symbol_import.open, "the import finished");
    let symbol = CellViewRef::new(&library, "testamp", "symbol");
    assert_eq!(state.model.workspace.content.active_view, symbol);
    let part = rspice_app_state::state::library_cell_placement_candidates(
        &state.model.library_manager,
        &state.model.workspace,
    )
    .into_iter()
    .find(|candidate| candidate.library == library && candidate.cell == "testamp")
    .expect("the shelf offers the new part");
    assert!(part.ready, "{}", part.unavailable_reason);
    assert_eq!(
        part.binding.terminal_order,
        ["In_p", "In_n", "V_p", "V_n", "OUT"]
    );
}

/// The import opens the symbol it made, and an open cell keeps its making from
/// being undone: the Edit menu says so, where it said there was nothing to
/// undo, and with the tab closed the import is undone.
#[test]
fn undo_after_an_import_says_that_the_symbol_is_open() {
    let vendor = Vendor::new();
    let mut replay = importing(&vendor.model_file());
    let draft = &mut replay.app.state.design.symbol_import;
    draft.accept_source("testamp.asy".to_owned(), testamp_asy());
    let library = draft.library.clone();
    replay.frames(Vec::new());
    replay.click(IMPORT, Role::Button);

    let app = &mut replay.app;
    assert_eq!(
        app.command_availability(ids::UNDO),
        CommandAvailability::Disabled(
            "Close testamp first. The step that made this cell cannot be undone while the cell \
             is open."
        )
    );
    let symbol = CellViewRef::new(&library, "testamp", "symbol");
    app.state.model.workspace.content.close_view(&symbol);
    assert!(app.command_availability(ids::UNDO).is_available());
}

/// A symbol naming a model no library holds is refused by name, with the
/// file to add; a cell of the name is never overwritten.
#[test]
fn an_import_is_refused_for_a_model_not_loaded_or_a_cell_that_exists() {
    let vendor = Vendor::new();
    let mut replay = importing(&vendor.model_file());
    let state = &mut replay.app.state;
    state.design.symbol_import.accept_source(
        "missing.asy".to_owned(),
        testamp_asy().replace("TESTAMP", "MISSING"),
    );
    let unresolved = import_candidate(&state.design.symbol_import, &state.model)
        .err()
        .expect("an unloaded model is named");
    assert!(
        unresolved.contains("MISSING") && unresolved.contains("testamp.lib"),
        "{unresolved}"
    );

    let library = state.design.symbol_import.library.clone();
    state
        .model
        .library_manager
        .get_library_mut(&library)
        .expect("the project library")
        .add_cell(rspice_app_state::state::Cell::new("testamp"));
    state
        .design
        .symbol_import
        .accept_source("testamp.asy".to_owned(), testamp_asy());
    let refusal = import_candidate(&state.design.symbol_import, &state.model)
        .err()
        .expect("an existing cell is refused");
    assert_eq!(
        refusal,
        format!("{library} already has a cell testamp: choose another name.")
    );
}

/// Draw frames until the model file of the symbol is read.
fn once_the_model_file_is_read(replay: &mut Replay) {
    for _ in 0..500 {
        replay.frames(Vec::new());
        let draft = &replay.app.state.design.symbol_import;
        if !matches!(draft.model_file, SymbolModelFile::Reading(..)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the model file was not read");
}

/// The model file a symbol names is found beside it and offered with a tick,
/// and it joins the project with the symbol as one step of Undo. Without the
/// tick there is nothing to import.
#[test]
fn the_model_file_beside_a_symbol_is_added_with_it_in_one_step() {
    let vendor = Vendor::new();
    let mut replay = importing_with(None);
    let draft = &mut replay.app.state.design.symbol_import;
    draft.accept_file(&vendor.0.join("testamp.asy"), testamp_asy());
    let library = draft.library.clone();
    once_the_model_file_is_read(&mut replay);

    let tick = "Add testamp.lib to the project";
    replay.click(tick, Role::CheckBox);
    let state = &replay.app.state;
    let refused = import_candidate(&state.design.symbol_import, &state.model).err();
    assert_eq!(
        refused.as_deref(),
        Some(
            "testamp.asy needs the subcircuit TESTAMP from testamp.lib, which the project does \
             not have."
        )
    );
    replay.click(tick, Role::CheckBox);
    replay.click(IMPORT, Role::Button);

    let held = |replay: &Replay| {
        let model = &replay.app.state.model;
        let cells = model.library_manager.get_library(&library);
        (
            cells
                .and_then(|library| library.get_cell("testamp"))
                .is_some(),
            (model.model_library_manager.libraries_sorted().iter())
                .any(|library| library.subcircuit_named("TESTAMP", &[]).is_some()),
        )
    };
    assert!(!replay.app.state.design.symbol_import.open);
    assert_eq!(held(&replay), (true, true));
    // The symbol is open, and is not taken back from under its own tab.
    assert!(replay.app.state.close_active_document());
    assert!(replay.app.state.undo_project_design().unwrap().is_some());
    assert_eq!(held(&replay), (false, false), "one step takes both back");
}

/// A symbol that names its library file in `SpiceModel` names the subcircuit
/// in `Value2`, and `Value` is only what its drawing shows.
#[test]
fn a_symbol_that_names_its_library_finds_its_subcircuit_there() {
    let vendor = Vendor::new();
    let source = testamp_asy().replace(
        "SYMATTR SpiceModel TESTAMP\nSYMATTR ModelFile lib/sub/testamp.lib\n",
        "SYMATTR Value Amp\nSYMATTR SpiceModel testamp.lib\nSYMATTR Value2 TESTAMP\n",
    );
    assert!(source.contains("Value2"), "{source}");
    let mut replay = importing_with(None);
    let draft = &mut replay.app.state.design.symbol_import;
    draft.accept_file(&vendor.0.join("testamp.asy"), source);
    once_the_model_file_is_read(&mut replay);
    let state = &replay.app.state;
    let preview = import_candidate(&state.design.symbol_import, &state.model);
    assert_eq!(preview.err(), None);
}

/// Where no such file lies beside the symbol the form says so and asks for
/// it; one that does not define the subcircuit is refused by name.
#[test]
fn a_model_file_not_beside_the_symbol_is_chosen() {
    let vendor = Vendor::new();
    let elsewhere = vendor.0.join("symbols");
    let other = vendor.0.join("other.lib");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(&other, "* another\n.subckt OTHER 1 2\nR1 1 2 1k\n.ends\n").unwrap();
    let mut replay = importing_with(None);
    let draft = &mut replay.app.state.design.symbol_import;
    draft.accept_file(&elsewhere.join("testamp.asy"), testamp_asy());
    let refusal = |replay: &Replay| {
        let state = &replay.app.state;
        import_candidate(&state.design.symbol_import, &state.model).err()
    };
    replay.frames(Vec::new());
    assert_eq!(
        refusal(&replay).as_deref(),
        Some(
            "testamp.asy needs the subcircuit TESTAMP from testamp.lib. That file is not in the \
             project, nor beside the symbol: choose it."
        )
    );

    for (file, wanted) in [
        (
            other,
            Some(
                "other.lib does not define the subcircuit TESTAMP. Choose the file that does."
                    .to_owned(),
            ),
        ),
        (vendor.model_file(), None),
    ] {
        script_next_choice(ScriptedChoice::Chose(file));
        // The second of the form's two buttons, under the one of the symbol.
        let buttons = replay.frames(Vec::new());
        let at = (buttons.iter())
            .filter(|control| control.role == Role::Button && control.label == BROWSE)
            .map(|control| control.center)
            .max_by(|one, other| one.y.total_cmp(&other.y))
            .expect("a button for the model file");
        replay.press_at(at);
        once_the_model_file_is_read(&mut replay);
        assert_eq!(refusal(&replay), wanted);
    }
}

/// A symbol LTspice saved with a micro sign in it is chosen as any other. A
/// file that cannot be read then takes its place: its reason stands alone,
/// not beside the first file's drawing.
#[test]
fn a_symbol_that_cannot_be_read_does_not_leave_the_one_before_it() {
    let vendor = Vendor::new();
    let symbol = vendor.0.join("testamp.asy");
    let mut bytes = testamp_asy().into_bytes();
    bytes.extend_from_slice(b"TEXT 0 0 Left 2 1\xb5F\n");
    std::fs::write(&symbol, bytes).unwrap();
    let mut replay = importing(&vendor.model_file());
    let choose = |replay: &mut Replay, file: PathBuf| {
        script_next_choice(ScriptedChoice::Chose(file));
        let buttons = replay.frames(Vec::new());
        let at = (buttons.iter())
            .filter(|control| control.role == Role::Button && control.label == BROWSE)
            .map(|control| control.center)
            .min_by(|one, other| one.y.total_cmp(&other.y))
            .expect("a button for the symbol");
        replay.press_at(at);
        replay.frames(Vec::new());
    };

    choose(&mut replay, symbol);
    let draft = &replay.app.state.design.symbol_import;
    assert_eq!(draft.source_name, "testamp.asy");
    assert!(draft.source_text.contains("1\u{b5}F"));

    choose(&mut replay, vendor.0.join("not there.asy"));
    let draft = &replay.app.state.design.symbol_import;
    assert_eq!(
        (draft.source_name.as_str(), draft.source_text.as_str()),
        ("", "")
    );
    let shown = replay.frames(Vec::new());
    let says = |text: &str| {
        shown
            .iter()
            .any(|control| control.label.contains(text) || control.value.contains(text))
    };
    assert!(says("The symbol file not there.asy could not be opened"));
    assert!(!says("the symbol, 5 pins"), "nothing of the first is drawn");
}

/// File > Import > LTspice symbol (.asy)... opens Import LTspice symbol,
/// drawn in the frame that chose it, on a library the reader may write.
#[test]
fn file_import_ltspice_symbol_opens_the_importer() {
    let mut replay = Replay::new();
    replay.click("File", Role::MenuItem);
    replay.click("Import", Role::MenuItem);
    replay.click("LTspice symbol (.asy)\u{2026}", Role::MenuItem);
    let shown = replay.frames(Vec::new());
    assert!(
        shown
            .iter()
            .any(|control| control.role == Role::Dialog && control.label == TITLE),
        "the importer is drawn"
    );
    let draft = &replay.app.state.design.symbol_import;
    assert!(draft.open);
    assert!(
        replay
            .app
            .state
            .model
            .library_manager
            .get_library(&draft.library)
            .is_some_and(|library| !library.read_only),
        "it imports into a library the reader may write"
    );
}
